//! The window for choosing a Windows image to fetch: from where, which
//! build, in which language and edition, and where to keep it.
//!
//! There are two places to get one from. Microsoft's update servers hand a
//! build out in pieces, which are put together here; a catalog says which
//! builds there are. And there is a list of ready-made disc images (see
//! [`crate::isos`]), some on Microsoft's own server and some that only a
//! browser can download.
//!
//! What there is to choose from is asked of the catalog as the user goes
//! along, on another thread (see [`worker::ask_catalog`]). The catalog limits
//! how often it may be asked and is not always there, so its answers are
//! kept, here for as long as the program runs and in a file from one run to
//! the next. A question is only put once the user has settled on something,
//! and a refusal is waited out rather than reported.
//!
//! The window is modal: [`choose`] returns when it is closed. Like the main
//! window, its handlers take `&self` and keep what changes in cells.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::Arc;

use uup::{Build, Choice, Stop};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{COLOR_BTNFACE, GetSysColorBrush};
use windows_sys::Win32::UI::Controls::{WC_BUTTONW, WC_COMBOBOXW, WC_EDITW, WC_LISTBOXW, WC_STATICW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BN_CLICKED, CBN_SELCHANGE, CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DispatchMessageW, GA_ROOT,
    GWLP_USERDATA, GetAncestor, GetMessageW, GetWindowLongPtrW, GetWindowRect, IDC_ARROW, IDCANCEL, IDOK, IsDialogMessageW, KillTimer,
    LBN_SELCHANGE, LoadCursorW, MB_ICONINFORMATION, MB_OK, MINMAXINFO, MSG, PostMessageW, PostQuitMessage, RegisterClassExW,
    SWP_NOACTIVATE, SWP_NOZORDER, SetTimer, SetWindowLongPtrW, SetWindowPos, TranslateMessage, WM_ACTIVATE, WM_APP, WM_CLOSE, WM_COMMAND,
    WM_CREATE, WM_DPICHANGED, WM_GETMINMAXINFO, WM_NCCREATE, WM_NCDESTROY, WM_SETFOCUS, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_CAPTION,
    WS_CLIPCHILDREN, WS_EX_CLIENTEDGE, WS_EX_CONTROLPARENT, WS_EX_DLGMODALFRAME, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_THICKFRAME,
    WS_VSCROLL,
};

use super::model;
use super::win32::{
    BS_AUTOCHECKBOX, BST_CHECKED, CBS_DROPDOWNLIST, CBS_HASSTRINGS, ES_AUTOHSCROLL, Font, LBS_NOINTEGRALHEIGHT, LBS_NOTIFY, SS_ENDELLIPSIS,
    SS_NOPREFIX, Window, choose_folder, instance, message_box, scale_override, ui_languages, wide,
};
use super::worker::{self, Answer, Answered, CatalogEvent, CatalogSink, Question};
use crate::images;
use crate::isos::{IsoFile, Release};

const CLASS: &str = "WoaDeployerFetch";
const TITLE: &str = "Fetch a Windows image";

/// Posted by the thread that asks the catalog; `lparam` is a boxed [`CatalogEvent`].
const WM_CATALOG: u32 = WM_APP + 2;
/// Fires once the choice of a build has stayed the same for a moment.
const TIMER_SETTLED: usize = 1;
const SETTLE_MILLISECONDS: u32 = 600;

// Control identifiers. Accessibility tools and the tests know the controls by these.
const ID_SEARCH_LABEL: i32 = 300;
const ID_SEARCH: i32 = 301;
const ID_FIND: i32 = 302;
const ID_BUILDS_LABEL: i32 = 303;
const ID_BUILDS: i32 = 304;
const ID_LANGUAGE_LABEL: i32 = 305;
const ID_LANGUAGES: i32 = 306;
const ID_EDITION_LABEL: i32 = 307;
const ID_EDITIONS: i32 = 308;
const ID_FOLDER_LABEL: i32 = 309;
const ID_FOLDER: i32 = 310;
const ID_BROWSE: i32 = 311;
const ID_FAST: i32 = 312;
const ID_NOTE: i32 = 313;
const ID_FETCH: i32 = 314;
const ID_SOURCE_LABEL: i32 = 315;
const ID_SOURCE: i32 = 316;

const LABEL_SOURCE: &str = "&Get it from:";
/// The places to get an image from, in the order of [`Source`].
const SOURCES: [&str; 2] = [
    "Microsoft's update servers, put together here (builds listed by uupdump.net)",
    "A ready-made disc image, .iso (listed by massgrave.dev)",
];
const LABEL_SEARCH: &str = "&Look for:";
const LABEL_FIND: &str = "&Search";
/// What the same button says for the list of disc images, which is not searched but read.
const LABEL_UPDATE: &str = "&Update list";
const LABEL_LANGUAGE: &str = "L&anguage:";
const LABEL_EDITION: &str = "&Edition:";
const LABEL_FOLDER: &str = "&Keep it in:";
const LABEL_BROWSE: &str = "B&rowse\u{2026}";
const LABEL_FAST: &str = "Do &not compress the image: quicker to make, more than twice the size";
const LABEL_FETCH: &str = "&Fetch";
const LABEL_CANCEL: &str = "Cancel";

const NOTE_READY: &str = "The files come from Microsoft's servers (about 3 GB for Windows 10) and the image is made of them on \
                          this computer. Allow 7 GB of room, or 12 GB without compression. Fetching has been tried with \
                          Windows 10; builds of Windows 11 may not work yet.";
const NOTE_BUILDS: &str = "Asking the catalog (uupdump.net) which builds there are\u{2026}";
const NOTE_LANGUAGES: &str = "Asking the catalog which languages this build comes in\u{2026}";
const NOTE_EDITIONS: &str = "Asking the catalog which editions this build comes in\u{2026}";
const NOTE_NO_BUILDS: &str = "The catalog lists no build of Windows for ARM64 that matches. Try other words, or a build number such \
                              as 19045.";
const NOTE_CHOOSE: &str = "Choose a build.";
const NOTE_DISCS: &str = "Reading the list of disc images (massgrave.dev/windows_arm_links)\u{2026}";
const NOTE_NO_DISCS: &str = "The list has no disc images in it.";
const NOTE_CHOOSE_DISC: &str = "Choose a disc image.";

/// What the user chose.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    /// A build from Microsoft's update servers, to be put together here.
    Build {
        build: Build,
        language: Choice,
        edition: Choice,
        /// The folder to keep fetched images in. The build gets a folder of its own inside.
        folder: PathBuf,
        /// Write the image uncompressed.
        fast: bool,
    },
    /// A ready-made disc image, to take the Windows image out of.
    Disc {
        /// What the release is called, for telling the user.
        release: String,
        file: IsoFile,
        folder: PathBuf,
    },
}

/// Where to get an image from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Source {
    #[default]
    Updates,
    Discs,
}

/// What is kept from one opening of the window to the next, so that the
/// catalog is not asked twice for the same thing.
#[derive(Default)]
pub struct Memory {
    /// What the search box held.
    search: Option<String>,
    /// The search that `builds` is the answer to.
    asked: Option<String>,
    builds: Vec<Build>,
    /// When the catalog gave that answer, in seconds since 1970, and whether
    /// it is an old one because the catalog could not be asked.
    listed: Option<(u64, bool)>,
    /// The build that was selected.
    build: Option<String>,
    /// The languages of the builds asked about so far.
    languages: HashMap<String, Vec<Choice>>,
    /// The editions of the builds and languages asked about so far.
    editions: HashMap<(String, String), Vec<Choice>>,
    /// The language and edition the user chose last.
    language: Option<String>,
    edition: Option<String>,
    folder: Option<String>,
    fast: bool,
    source: Source,
    /// The list of disc images, with when it was read and whether it is an
    /// old one because its source could not be read.
    discs: Option<(Vec<Release>, u64, bool)>,
    /// The release that was selected in it, and the language chosen last.
    disc: Option<String>,
    disc_language: Option<String>,
}

impl Memory {
    /// The folder fetched images are kept in: the one chosen last, or the usual one.
    pub fn folder(&self) -> PathBuf {
        self.folder.as_ref().map(PathBuf::from).unwrap_or_else(images::default_dir)
    }
}

struct Controls {
    source_label: Window,
    source: Window,
    search_label: Window,
    search: Window,
    find: Window,
    builds_label: Window,
    builds: Window,
    language_label: Window,
    languages: Window,
    edition_label: Window,
    editions: Window,
    folder_label: Window,
    folder: Window,
    browse: Window,
    fast: Window,
    note: Window,
    fetch: Window,
    cancel: Window,
}

/// A question that is on its way to the catalog.
struct Pending {
    ticket: u64,
    question: Question,
    stop: Stop,
}

struct Chooser {
    hwnd: Cell<Window>,
    owner: Window,
    dpi: Cell<u32>,
    memory: Rc<RefCell<Memory>>,
    controls: OnceCell<Controls>,
    font: RefCell<Font>,
    /// What the three lists show, in their order.
    builds: RefCell<Vec<Build>>,
    languages: RefCell<Vec<Choice>>,
    editions: RefCell<Vec<Choice>>,
    /// The same for disc images: the releases, and the files of the selected one, one per language.
    discs: RefCell<Vec<Release>>,
    files: RefCell<Vec<IsoFile>>,
    pending: RefCell<Option<Pending>>,
    tickets: Cell<u64>,
    min_height: Cell<i32>,
    /// The control that had the keyboard when another window came to the front.
    focus: Cell<Window>,
    result: RefCell<Option<Request>>,
    done: Cell<bool>,
}

/// Register the window class. Call once, before [`choose`].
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
        class.hbrBackground = GetSysColorBrush(COLOR_BTNFACE);
        class.lpszClassName = class_name.as_ptr();
        RegisterClassExW(&class);
    }
}

/// Let the user choose an image to fetch. Returns when the window is closed:
/// with the choice, or with `None` when the user thought better of it.
/// `owner` cannot be used meanwhile.
pub fn choose(owner: Window, memory: Rc<RefCell<Memory>>) -> Option<Request> {
    let chooser = Chooser {
        hwnd: Cell::new(Window::NONE),
        owner,
        dpi: Cell::new(96),
        memory,
        controls: OnceCell::new(),
        font: RefCell::new(Font(null_mut())),
        builds: RefCell::default(),
        languages: RefCell::default(),
        editions: RefCell::default(),
        discs: RefCell::default(),
        files: RefCell::default(),
        pending: RefCell::new(None),
        tickets: Cell::new(0),
        min_height: Cell::new(0),
        focus: Cell::new(Window::NONE),
        result: RefCell::new(None),
        done: Cell::new(false),
    };
    let (class_name, title) = (wide(CLASS), wide(TITLE));
    // SAFETY: the class was registered by `register` and the strings outlive
    // the call. The window is given a pointer to `chooser`, which lives until
    // this function returns, by when the window has been destroyed.
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_CLIPCHILDREN,
            0,
            0,
            0,
            0,
            owner.0,
            null_mut(),
            instance(),
            (&raw const chooser).cast(),
        );
        if hwnd.is_null() {
            return None;
        }
        owner.enable(false);
        Window(hwnd).show(true);

        let mut message: MSG = std::mem::zeroed();
        while !chooser.done.get() {
            match GetMessageW(&mut message, null_mut(), 0, 0) {
                // The program is ending: pass that on to the loop this one runs inside.
                0 => {
                    PostQuitMessage(message.wParam as i32);
                    break;
                }
                -1 => break,
                _ => {}
            }
            let top = GetAncestor(message.hwnd, GA_ROOT);
            if !top.is_null() && IsDialogMessageW(top, &message) != 0 {
                continue;
            }
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        chooser.withdraw();
        // The owner has to be usable again before this window goes, or
        // Windows hands the keyboard to some other program.
        owner.enable(true);
        chooser.hwnd.get().destroy();
    }
    chooser.result.take()
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: the pointer stored with the window is the chooser on the stack
    // of `choose`, which destroys the window before it returns. Only shared
    // references are made from it, on the one thread that owns the window.
    unsafe {
        if message == WM_NCCREATE {
            let chooser = (*(lparam as *const CREATESTRUCTW)).lpCreateParams as *const Chooser;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, chooser as isize);
            (*chooser).hwnd.set(Window(hwnd));
            return DefWindowProcW(hwnd, message, wparam, lparam);
        }
        let chooser = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Chooser;
        if chooser.is_null() {
            return DefWindowProcW(hwnd, message, wparam, lparam);
        }
        if message == WM_NCDESTROY {
            // Destroyed by `choose`, or with its owner: either way it is over.
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            (*chooser).done.set(true);
            (*chooser).hwnd.set(Window::NONE);
            return DefWindowProcW(hwnd, message, wparam, lparam);
        }
        // A panic must not unwind into Windows; the window closes instead.
        match catch_unwind(AssertUnwindSafe(|| (*chooser).handle(message, wparam, lparam))) {
            Ok(Some(result)) => result,
            Ok(None) => DefWindowProcW(hwnd, message, wparam, lparam),
            Err(_) => {
                (*chooser).done.set(true);
                DefWindowProcW(hwnd, message, wparam, lparam)
            }
        }
    }
}

/// A path as typed or pasted: without the quotes that "Copy as path" adds.
fn clean_path(text: &str) -> String {
    text.trim().trim_matches('"').trim().to_string()
}

impl Chooser {
    fn controls(&self) -> &Controls {
        self.controls.get().expect("the controls are created with the window")
    }

    /// Device-independent pixels to real ones.
    fn px(&self, dip: i32) -> i32 {
        dip * self.dpi.get() as i32 / 96
    }

    fn note(&self, text: &str) {
        self.controls().note.set_text(text);
    }

    /// Handle a message; `None` leaves it to Windows.
    fn handle(&self, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match message {
            WM_CREATE => {
                self.create();
                Some(0)
            }
            WM_SIZE => {
                self.layout();
                Some(0)
            }
            WM_GETMINMAXINFO => {
                let hwnd = self.hwnd.get();
                let (width, height) = hwnd.client_size();
                let mut outer = RECT { left: 0, top: 0, right: 0, bottom: 0 };
                // SAFETY: `outer` is a live output, and `lparam` points to the
                // structure Windows wants filled in for this message.
                unsafe {
                    GetWindowRect(hwnd.0, &mut outer);
                    let frame = ((outer.right - outer.left) - width, (outer.bottom - outer.top) - height);
                    let info = &mut *(lparam as *mut MINMAXINFO);
                    info.ptMinTrackSize.x = self.px(520) + frame.0;
                    info.ptMinTrackSize.y = self.min_height.get().max(self.px(300)) + frame.1;
                }
                Some(0)
            }
            WM_DPICHANGED => {
                self.dpi.set(scale_override().unwrap_or((wparam >> 16) as u32 & 0xffff));
                self.apply_font();
                // SAFETY: for this message `lparam` points to the rectangle Windows suggests.
                unsafe {
                    let suggested = &*(lparam as *const RECT);
                    let (width, height) = (suggested.right - suggested.left, suggested.bottom - suggested.top);
                    SetWindowPos(
                        self.hwnd.get().0,
                        null_mut(),
                        suggested.left,
                        suggested.top,
                        width,
                        height,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                self.layout();
                Some(0)
            }
            WM_COMMAND => {
                self.on_command((wparam & 0xffff) as i32, (wparam >> 16) as u32 & 0xffff);
                Some(0)
            }
            // Windows gives the keyboard to the window itself when it comes
            // to the front; hand it on to the control that had it before.
            WM_ACTIVATE => {
                let focused = Window::focused();
                if wparam & 0xffff == 0 && focused.is_inside(self.hwnd.get()) {
                    self.focus.set(focused);
                }
                None
            }
            WM_SETFOCUS => {
                let last = self.focus.get();
                if last.is_inside(self.hwnd.get()) {
                    last.focus();
                } else if let Some(c) = self.controls.get() {
                    c.search.focus();
                }
                Some(0)
            }
            WM_TIMER if wparam == TIMER_SETTLED => {
                self.build_chosen(true);
                Some(0)
            }
            WM_CATALOG => {
                // SAFETY: only `sink` posts this message, with a box it has given up.
                let event = unsafe { Box::from_raw(lparam as *mut CatalogEvent) };
                self.on_catalog(*event);
                Some(0)
            }
            WM_CLOSE => {
                self.finish();
                Some(0)
            }
            _ => None,
        }
    }

    // --- building the window ------------------------------------------------

    fn create(&self) {
        let hwnd = self.hwnd.get();
        self.dpi.set(scale_override().unwrap_or_else(|| self.owner.dpi()));
        let tab = WS_TABSTOP;
        let drop_down = CBS_DROPDOWNLIST | CBS_HASSTRINGS | WS_VSCROLL | tab;
        let list = LBS_NOTIFY | LBS_NOINTEGRALHEIGHT | WS_VSCROLL | tab;
        let controls = Controls {
            source_label: Window::child(hwnd, WC_STATICW, LABEL_SOURCE, 0, 0, ID_SOURCE_LABEL),
            source: Window::child(hwnd, WC_COMBOBOXW, "", drop_down, 0, ID_SOURCE),
            search_label: Window::child(hwnd, WC_STATICW, LABEL_SEARCH, 0, 0, ID_SEARCH_LABEL),
            search: Window::child(hwnd, WC_EDITW, "", ES_AUTOHSCROLL | tab, WS_EX_CLIENTEDGE, ID_SEARCH),
            find: Window::child(hwnd, WC_BUTTONW, LABEL_FIND, tab, 0, ID_FIND),
            builds_label: Window::child(hwnd, WC_STATICW, &model::builds_heading(None, false), SS_ENDELLIPSIS, 0, ID_BUILDS_LABEL),
            builds: Window::child(hwnd, WC_LISTBOXW, "", list, WS_EX_CLIENTEDGE, ID_BUILDS),
            language_label: Window::child(hwnd, WC_STATICW, LABEL_LANGUAGE, 0, 0, ID_LANGUAGE_LABEL),
            languages: Window::child(hwnd, WC_COMBOBOXW, "", drop_down, 0, ID_LANGUAGES),
            edition_label: Window::child(hwnd, WC_STATICW, LABEL_EDITION, 0, 0, ID_EDITION_LABEL),
            editions: Window::child(hwnd, WC_COMBOBOXW, "", drop_down, 0, ID_EDITIONS),
            folder_label: Window::child(hwnd, WC_STATICW, LABEL_FOLDER, 0, 0, ID_FOLDER_LABEL),
            folder: Window::child(hwnd, WC_EDITW, "", ES_AUTOHSCROLL | tab, WS_EX_CLIENTEDGE, ID_FOLDER),
            browse: Window::child(hwnd, WC_BUTTONW, LABEL_BROWSE, tab, 0, ID_BROWSE),
            fast: Window::child(hwnd, WC_BUTTONW, LABEL_FAST, BS_AUTOCHECKBOX | tab, 0, ID_FAST),
            note: Window::child(hwnd, WC_STATICW, "", SS_NOPREFIX, 0, ID_NOTE),
            fetch: Window::child(hwnd, WC_BUTTONW, LABEL_FETCH, tab, 0, ID_FETCH),
            cancel: Window::child(hwnd, WC_BUTTONW, LABEL_CANCEL, tab, 0, IDCANCEL),
        };
        let _ = self.controls.set(controls);
        self.apply_font();
        self.place_over_owner();

        // Put back what was there the last time.
        let (search, folder, fast, source) = {
            let memory = self.memory.borrow();
            (
                memory.search.clone().unwrap_or_else(|| model::FIRST_SEARCH.to_string()),
                memory.folder().display().to_string(),
                memory.fast,
                memory.source,
            )
        };
        let c = self.controls();
        c.source.set_items(&SOURCES.map(str::to_string), Some(source as usize));
        c.search.set_text(&search);
        c.folder.set_text(&folder);
        c.fast.send(BM_SETCHECK, usize::from(fast), 0);
        self.enter_source();
    }

    fn source(&self) -> Source {
        self.memory.borrow().source
    }

    /// Show what the selected source has to offer: what is known of it
    /// already, or else what it says when asked.
    fn enter_source(&self) {
        // SAFETY: stops the timer started in `build_chosen`, if it is running.
        unsafe { KillTimer(self.hwnd.get().0, TIMER_SETTLED) };
        self.withdraw();
        let c = self.controls();
        let discs = self.source() == Source::Discs;
        // Builds are searched for; the list of disc images is short and read whole.
        c.search_label.enable(!discs);
        c.search.enable(!discs);
        c.find.set_text(if discs { LABEL_UPDATE } else { LABEL_FIND });
        // A disc image is used as it is: its editions are chosen once it is here, and nothing is compressed.
        c.edition_label.enable(!discs);
        c.fast.enable(!discs);
        self.builds.borrow_mut().clear();
        self.discs.borrow_mut().clear();
        c.builds.set_lines(&[], None);
        self.clear_languages();
        if discs {
            let known = self.memory.borrow().discs.as_ref().map(|(releases, ..)| releases.clone());
            match known {
                Some(releases) => self.show_discs(releases),
                None => self.list_discs(false),
            }
        } else {
            let known = {
                let memory = self.memory.borrow();
                memory.asked.is_some().then(|| memory.builds.clone())
            };
            match known {
                Some(builds) => self.show_builds(builds),
                None => self.search(false),
            }
        }
    }

    /// Size the window for the display it is on and centre it over its owner.
    fn place_over_owner(&self) {
        let (width, height) = (self.px(640), self.px(640));
        let mut over = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: `over` is a live output; both handles are windows of this thread.
        unsafe {
            GetWindowRect(self.owner.0, &mut over);
            let x = over.left + ((over.right - over.left) - width) / 2;
            let y = over.top + ((over.bottom - over.top) - height) / 2;
            SetWindowPos(self.hwnd.get().0, null_mut(), x, y, width, height, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    fn apply_font(&self) {
        let font = Font::message(self.dpi.get());
        if let Some(c) = self.controls.get() {
            for window in [
                c.source_label,
                c.source,
                c.search_label,
                c.search,
                c.find,
                c.builds_label,
                c.builds,
                c.language_label,
                c.languages,
                c.edition_label,
                c.editions,
                c.folder_label,
                c.folder,
                c.browse,
                c.fast,
                c.note,
                c.fetch,
                c.cancel,
            ] {
                window.set_font(&font);
            }
        }
        // The previous font is deleted here, now that nothing uses it.
        *self.font.borrow_mut() = font;
    }

    /// Put every control where it belongs for the current window size, and
    /// in the order the Tab key should visit them.
    fn layout(&self) {
        let Some(c) = self.controls.get() else { return };
        let Ok(font) = self.font.try_borrow() else { return };
        let hwnd = self.hwnd.get();
        let (width, height) = hwnd.client_size();
        if width <= 0 || height <= 0 {
            return;
        }
        let px = |dip: i32| self.px(dip);
        let (margin, gap) = (px(12), px(8));
        let inner = (width - 2 * margin).max(px(200));
        let right = margin + inner;
        let line = font.measure(hwnd, "Ag", None).1;
        let row = (line + px(8)).max(px(23));
        let button = (line + px(11)).max(px(26));
        let text_width = |text: &str| font.measure(hwnd, &text.replace('&', ""), None).0;
        let button_width = |text: &str| (text_width(text) + px(28)).max(px(88));

        let mut previous = Window::NONE;
        let mut put = |window: Window, x: i32, y: i32, w: i32, h: i32| {
            window.place(previous, x, y, w, h);
            previous = window;
        };
        // A drop-down list is as tall as its font makes it; the height given is for its list.
        let drop = px(300);
        // The fields of the rows that have a label in front start in one column.
        let labels = [LABEL_SOURCE, LABEL_SEARCH, LABEL_LANGUAGE, LABEL_EDITION, LABEL_FOLDER];
        let label = labels.iter().map(|text| text_width(text)).max().unwrap_or(0) + px(10);
        let field = margin + label;
        let mut y = margin;

        put(c.source_label, margin, y + (button - line) / 2, label, line);
        put(c.source, field, y + (button - row) / 2, right - field, drop);
        y += button + px(4);
        // The button says one of two things; it is as wide as the wider.
        let find = button_width(LABEL_FIND).max(button_width(LABEL_UPDATE));
        put(c.search_label, margin, y + (button - line) / 2, label, line);
        put(c.search, field, y + (button - row) / 2, right - field - find - gap, row);
        put(c.find, right - find, y, find, button);
        y += button + gap + px(2);
        put(c.builds_label, margin, y, inner, line);
        y += line + px(4);

        // Everything below the list has a fixed height; the list takes what is left.
        let note = 5 * line;
        let below = 2 * (button + px(4)) + (button + gap) + (row + gap) + (note + gap) + button + margin;
        let list = (height - y - gap - below).max(px(40));
        put(c.builds, margin, y, inner, list);
        y += list + gap;

        let choice = (right - field).min(px(380));
        put(c.language_label, margin, y + (button - line) / 2, label, line);
        put(c.languages, field, y + (button - row) / 2, choice, drop);
        y += button + px(4);
        put(c.edition_label, margin, y + (button - line) / 2, label, line);
        put(c.editions, field, y + (button - row) / 2, choice, drop);
        y += button + px(4);

        let browse = button_width(LABEL_BROWSE);
        put(c.folder_label, margin, y + (button - line) / 2, label, line);
        put(c.folder, field, y + (button - row) / 2, right - field - browse - gap, row);
        put(c.browse, right - browse, y, browse, button);
        y += button + gap;
        put(c.fast, field, y, (text_width(LABEL_FAST) + px(28)).min(right - field), row);
        y += row + gap;
        put(c.note, margin, y, inner, note);
        y += note + gap;

        let (fetch, cancel) = (button_width(LABEL_FETCH), button_width(LABEL_CANCEL));
        put(c.fetch, right - cancel - gap - fetch, y, fetch, button);
        put(c.cancel, right - cancel, y, cancel, button);
        let above = margin + button + px(4) + button + gap + px(2) + line + px(4);
        self.min_height.set(above + px(90) + gap + below);
    }

    // --- asking the catalog -----------------------------------------------------

    /// Where the thread that asks sends what it learns: posted to this window.
    fn sink(&self) -> CatalogSink {
        let target = self.hwnd.get().0 as isize;
        Arc::new(move |event| {
            let event = Box::into_raw(Box::new(event));
            // SAFETY: posting to a window that is gone fails, in which case
            // the event is taken back and dropped here.
            unsafe {
                if PostMessageW(target as HWND, WM_CATALOG, 0, event as isize) == 0 {
                    drop(Box::from_raw(event));
                }
            }
        })
    }

    /// Give up the question that is on its way, if there is one.
    fn withdraw(&self) {
        if let Some(pending) = self.pending.take() {
            pending.stop.request();
        }
    }

    /// Put a question to the catalog, in place of any that is on its way.
    fn ask(&self, question: Question, note: &str) {
        self.withdraw();
        let ticket = self.tickets.get() + 1;
        self.tickets.set(ticket);
        let stop = Stop::new();
        *self.pending.borrow_mut() = Some(Pending { ticket, question: question.clone(), stop: stop.clone() });
        self.note(note);
        self.update_enabled();
        worker::ask_catalog(self.sink(), ticket, question, stop);
    }

    fn on_catalog(&self, event: CatalogEvent) {
        let waited_for = |ticket: u64| self.pending.borrow().as_ref().is_some_and(|pending| pending.ticket == ticket);
        match event {
            CatalogEvent::Waiting { ticket, seconds } if waited_for(ticket) => {
                self.note(&format!(
                    "The catalog limits how often it may be asked, and has been asked a lot just now. Asking again in {seconds} s\u{2026}"
                ));
            }
            CatalogEvent::Answered { ticket, result } if waited_for(ticket) => {
                let Some(pending) = self.pending.take() else { return };
                match (pending.question, result) {
                    (Question::Builds { search, .. }, Ok(Answered { answer: Answer::Builds(builds), asked, problem })) => {
                        {
                            let mut memory = self.memory.borrow_mut();
                            memory.asked = Some(search);
                            memory.builds = builds.clone();
                            memory.listed = Some((asked, problem.is_some()));
                        }
                        self.show_builds(builds);
                    }
                    (Question::Languages(id), Ok(Answered { answer: Answer::Languages(languages), .. })) => {
                        self.memory.borrow_mut().languages.insert(id, languages.clone());
                        self.show_languages(languages);
                    }
                    (Question::Editions { id, language }, Ok(Answered { answer: Answer::Editions(editions), .. })) => {
                        self.memory.borrow_mut().editions.insert((id, language), editions.clone());
                        self.show_editions(editions);
                    }
                    (Question::Discs { .. }, Ok(Answered { answer: Answer::Discs(releases), asked, problem })) => {
                        self.memory.borrow_mut().discs = Some((releases.clone(), asked, problem.is_some()));
                        self.show_discs(releases);
                    }
                    (question, Err(message)) => {
                        let again = match question {
                            Question::Discs { .. } => "Press Update list to try again.",
                            Question::Builds { .. } => "Press Search to try again.",
                            Question::Languages(_) => "Choose the build again, or press Search, to try once more.",
                            Question::Editions { .. } => "Choose the language again, or press Search, to try once more.",
                        };
                        self.note(&format!("That did not work: {message}. {again}"));
                        self.update_enabled();
                    }
                    // An answer to another question than the one asked: not something the worker sends.
                    (_, Ok(_)) => self.update_enabled(),
                }
            }
            // About a question nobody waits for any more.
            _ => {}
        }
    }

    // --- the three lists ------------------------------------------------------------

    fn chosen_build(&self) -> Option<Build> {
        self.controls().builds.selected_line().and_then(|index| self.builds.borrow().get(index).cloned())
    }

    fn chosen_language(&self) -> Option<Choice> {
        self.controls().languages.selected().and_then(|index| self.languages.borrow().get(index).cloned())
    }

    fn chosen_edition(&self) -> Option<Choice> {
        self.controls().editions.selected().and_then(|index| self.editions.borrow().get(index).cloned())
    }

    fn chosen_disc(&self) -> Option<Release> {
        self.controls().builds.selected_line().and_then(|index| self.discs.borrow().get(index).cloned())
    }

    fn chosen_file(&self) -> Option<IsoFile> {
        self.controls().languages.selected().and_then(|index| self.files.borrow().get(index).cloned())
    }

    fn clear_languages(&self) {
        self.languages.borrow_mut().clear();
        self.files.borrow_mut().clear();
        self.controls().languages.set_items(&[], None);
        self.clear_editions();
    }

    // --- disc images ------------------------------------------------------------------

    /// Read the list of disc images. `again` when the user asks for it
    /// outright: then a copy read more than a few minutes ago will not do.
    fn list_discs(&self, again: bool) {
        let c = self.controls();
        self.discs.borrow_mut().clear();
        c.builds.set_lines(&[], None);
        c.builds_label.set_text(&model::discs_heading(None, false));
        self.clear_languages();
        self.ask(Question::Discs { again }, NOTE_DISCS);
    }

    fn show_discs(&self, releases: Vec<Release>) {
        // The list may be a copy read earlier; the heading says so.
        let listed = self.memory.borrow().discs.as_ref().map(|(_, asked, unreachable)| (*asked, *unreachable));
        let age = listed.map(|(asked, _)| uup::cache::now().saturating_sub(asked));
        self.controls().builds_label.set_text(&model::discs_heading(age, listed.is_some_and(|(_, unreachable)| unreachable)));
        let labels: Vec<String> = releases.iter().map(model::release_label).collect();
        // The release chosen last time if it is among them, else the first.
        let last = self.memory.borrow().disc.clone();
        let selected = last.and_then(|name| releases.iter().position(|release| release.name == name)).or(if releases.is_empty() {
            None
        } else {
            Some(0)
        });
        *self.discs.borrow_mut() = releases;
        self.controls().builds.set_lines(&labels, selected);
        self.disc_chosen();
    }

    /// Show the languages the selected release has a disc image in.
    fn disc_chosen(&self) {
        self.clear_languages();
        let Some(release) = self.chosen_disc() else {
            self.note(if self.discs.borrow().is_empty() { NOTE_NO_DISCS } else { NOTE_CHOOSE_DISC });
            self.update_enabled();
            return;
        };
        self.memory.borrow_mut().disc = Some(release.name.clone());
        let labels: Vec<String> = release.files.iter().map(|file| file.language.clone()).collect();
        let last = self.memory.borrow().disc_language.clone();
        let selected = model::first_language(&release.files, last.as_deref());
        *self.files.borrow_mut() = release.files;
        self.controls().languages.set_items(&labels, selected);
        self.disc_language_chosen();
    }

    /// Say what there is to know about the disc image that is selected.
    fn disc_language_chosen(&self) {
        if let (Some(release), Some(file)) = (self.chosen_disc(), self.chosen_file()) {
            self.note(&model::disc_note(&release, &file));
        }
        self.update_enabled();
    }

    // --- builds from the update servers ---------------------------------------------------

    fn clear_editions(&self) {
        self.editions.borrow_mut().clear();
        self.controls().editions.set_items(&[], None);
    }

    /// List the builds that match what the search box holds. `again` when
    /// the user asks for it outright: then an answer the catalog gave more
    /// than a few minutes ago will not do.
    fn search(&self, again: bool) {
        let c = self.controls();
        let text = c.search.text().trim().to_string();
        self.memory.borrow_mut().search = Some(text.clone());
        self.builds.borrow_mut().clear();
        c.builds.set_lines(&[], None);
        c.builds_label.set_text(&model::builds_heading(None, false));
        self.clear_languages();
        self.ask(Question::Builds { search: text, again }, NOTE_BUILDS);
    }

    fn show_builds(&self, builds: Vec<Build>) {
        // The list may be one the catalog gave earlier; the heading says so.
        let listed = self.memory.borrow().listed;
        let age = listed.map(|(asked, _)| uup::cache::now().saturating_sub(asked));
        self.controls().builds_label.set_text(&model::builds_heading(age, listed.is_some_and(|(_, unreachable)| unreachable)));
        let labels: Vec<String> = builds.iter().map(model::build_label).collect();
        // The build chosen last time if it is among them, else the newest.
        let last = self.memory.borrow().build.clone();
        let selected =
            last.and_then(|id| builds.iter().position(|build| build.id == id)).or(if builds.is_empty() { None } else { Some(0) });
        *self.builds.borrow_mut() = builds;
        self.controls().builds.set_lines(&labels, selected);
        self.build_chosen(true);
    }

    /// Show the languages of the build that is selected. When they have to
    /// be asked for, that waits until `settled`: someone going down the list
    /// with the arrow keys passes many builds they do not want.
    fn build_chosen(&self, settled: bool) {
        // SAFETY: stops the timer started below, if it is running.
        unsafe { KillTimer(self.hwnd.get().0, TIMER_SETTLED) };
        self.withdraw();
        self.clear_languages();
        let Some(build) = self.chosen_build() else {
            self.note(if self.builds.borrow().is_empty() { NOTE_NO_BUILDS } else { NOTE_CHOOSE });
            self.update_enabled();
            return;
        };
        self.memory.borrow_mut().build = Some(build.id.clone());
        let known = self.memory.borrow().languages.get(&build.id).cloned();
        match known {
            Some(languages) => self.show_languages(languages),
            None if settled => self.ask(Question::Languages(build.id), NOTE_LANGUAGES),
            None => {
                self.note(NOTE_LANGUAGES);
                self.update_enabled();
                // SAFETY: the timer belongs to this window and is killed when it fires (see above).
                unsafe { SetTimer(self.hwnd.get().0, TIMER_SETTLED, SETTLE_MILLISECONDS, None) };
            }
        }
    }

    fn show_languages(&self, languages: Vec<Choice>) {
        let labels: Vec<String> = languages.iter().map(model::choice_label).collect();
        // The language chosen last time, else one Windows itself is shown in, else English.
        let mut preferred = ui_languages();
        preferred.extend(["en-us".to_string(), "en-gb".to_string()]);
        let last = self.memory.borrow().language.clone();
        let selected = model::first_choice(&languages, last.as_deref(), &preferred);
        *self.languages.borrow_mut() = languages;
        self.controls().languages.set_items(&labels, selected);
        self.language_chosen();
    }

    /// Show the editions of the selected build in the selected language.
    fn language_chosen(&self) {
        self.withdraw();
        self.clear_editions();
        let (Some(build), Some(language)) = (self.chosen_build(), self.chosen_language()) else {
            self.update_enabled();
            return;
        };
        let known = self.memory.borrow().editions.get(&(build.id.clone(), language.code.clone())).cloned();
        match known {
            Some(editions) => self.show_editions(editions),
            None => self.ask(Question::Editions { id: build.id, language: language.code }, NOTE_EDITIONS),
        }
    }

    fn show_editions(&self, editions: Vec<Choice>) {
        let labels: Vec<String> = editions.iter().map(model::choice_label).collect();
        let last = self.memory.borrow().edition.clone();
        let selected = model::first_choice(&editions, last.as_deref(), &["professional".to_string()]);
        *self.editions.borrow_mut() = editions;
        self.controls().editions.set_items(&labels, selected);
        self.note(NOTE_READY);
        self.update_enabled();
    }

    /// A list with nothing in it cannot be opened, and there is nothing to
    /// fetch before a build, a language and an edition are chosen (for a
    /// disc image: a release and a language).
    fn update_enabled(&self) {
        let c = self.controls();
        let discs = self.source() == Source::Discs;
        c.languages.enable(if discs { !self.files.borrow().is_empty() } else { !self.languages.borrow().is_empty() });
        c.editions.enable(!discs && !self.editions.borrow().is_empty());
        let complete = if discs {
            self.chosen_disc().is_some() && self.chosen_file().is_some()
        } else {
            self.chosen_build().is_some() && self.chosen_language().is_some() && self.chosen_edition().is_some()
        };
        // Disabling the control that has the focus would leave the keyboard nowhere.
        if !complete && Window::focused() == c.fetch {
            c.builds.focus();
        }
        c.fetch.enable(complete);
    }

    // --- what the controls do -----------------------------------------------------

    fn on_command(&self, id: i32, code: u32) {
        match (id, code) {
            (IDCANCEL, _) => self.finish(),
            // Enter: in the search box it searches, anywhere else it fetches.
            (IDOK, _) => {
                if Window::focused() == self.controls().search {
                    self.search(true);
                } else if self.controls().fetch.is_enabled() {
                    self.accept();
                }
            }
            (ID_SOURCE, CBN_SELCHANGE) => {
                let source =
                    if self.controls().source.selected() == Some(Source::Discs as usize) { Source::Discs } else { Source::Updates };
                if source != self.source() {
                    self.memory.borrow_mut().source = source;
                    self.enter_source();
                }
            }
            (ID_FIND, BN_CLICKED) if self.source() == Source::Discs => self.list_discs(true),
            (ID_FIND, BN_CLICKED) => self.search(true),
            (ID_BUILDS, LBN_SELCHANGE) if self.source() == Source::Discs => self.disc_chosen(),
            (ID_BUILDS, LBN_SELCHANGE) => self.build_chosen(false),
            (ID_LANGUAGES, CBN_SELCHANGE) if self.source() == Source::Discs => {
                let chosen = self.chosen_file().map(|file| file.language);
                self.memory.borrow_mut().disc_language = chosen;
                self.disc_language_chosen();
            }
            (ID_LANGUAGES, CBN_SELCHANGE) => {
                let chosen = self.chosen_language().map(|language| language.code);
                self.memory.borrow_mut().language = chosen;
                self.language_chosen();
            }
            (ID_EDITIONS, CBN_SELCHANGE) => {
                let chosen = self.chosen_edition().map(|edition| edition.code);
                self.memory.borrow_mut().edition = chosen;
                self.update_enabled();
            }
            (ID_BROWSE, BN_CLICKED) => {
                let folder = self.controls().folder;
                let current = PathBuf::from(clean_path(&folder.text()));
                let title = "Choose the folder to keep fetched images in. Each build gets a folder of its own inside.";
                if let Some(chosen) = choose_folder(self.hwnd.get(), title, Some(&current)) {
                    folder.set_text(&chosen.display().to_string());
                }
            }
            (ID_FETCH, BN_CLICKED) => self.accept(),
            _ => {}
        }
    }

    /// Note what the boxes hold for the next time, and close.
    fn finish(&self) {
        if let Some(c) = self.controls.get() {
            let mut memory = self.memory.borrow_mut();
            memory.search = Some(c.search.text().trim().to_string());
            memory.folder = Some(clean_path(&c.folder.text())).filter(|folder| !folder.is_empty());
            memory.fast = c.fast.send(BM_GETCHECK, 0, 0) == BST_CHECKED;
        }
        self.done.set(true);
    }

    /// The folder to keep images in, as typed; asks for a usable one if it is not.
    fn folder(&self) -> Option<PathBuf> {
        let c = self.controls();
        let folder = clean_path(&c.folder.text());
        let problem = if folder.is_empty() {
            "Choose a folder to keep the image in first."
        } else if !Path::new(&folder).is_absolute() {
            "Give the folder with its drive, as in D:\\Images."
        } else {
            return Some(PathBuf::from(folder));
        };
        message_box(self.hwnd.get(), TITLE, problem, MB_OK | MB_ICONINFORMATION);
        c.folder.focus();
        None
    }

    /// Close with what is chosen, if it is all there.
    fn accept(&self) {
        let request = if self.source() == Source::Discs {
            let (Some(release), Some(file)) = (self.chosen_disc(), self.chosen_file()) else { return };
            let Some(folder) = self.folder() else { return };
            self.memory.borrow_mut().disc_language = Some(file.language.clone());
            Request::Disc { release: release.label(), file, folder }
        } else {
            let (Some(build), Some(language), Some(edition)) = (self.chosen_build(), self.chosen_language(), self.chosen_edition()) else {
                return;
            };
            let Some(folder) = self.folder() else { return };
            {
                let mut memory = self.memory.borrow_mut();
                memory.language = Some(language.code.clone());
                memory.edition = Some(edition.code.clone());
            }
            let fast = self.controls().fast.send(BM_GETCHECK, 0, 0) == BST_CHECKED;
            Request::Build { build, language, edition, folder, fast }
        };
        *self.result.borrow_mut() = Some(request);
        self.finish();
    }
}
