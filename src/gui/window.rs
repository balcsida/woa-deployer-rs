//! The main window: choose a device, fill in what its script needs, try a
//! dry run, deploy.
//!
//! Everything slow (reading disks, downloading, running a script) happens on
//! other threads (see [`worker`]) and comes back as events posted to the
//! window, so the window stays responsive throughout.
//!
//! Handlers take `&self` and keep what changes in cells, because Windows
//! calls back into the window while a handler is still running (a message
//! box, a control reporting a change made by the handler itself). For the
//! same reason no cell is held borrowed across a call that shows a dialog.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use uup::Stop;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{COLOR_BTNFACE, COLOR_WINDOW, GetSysColor, GetSysColorBrush, HDC, SetBkColor};
use windows_sys::Win32::UI::Controls::{
    BCM_SETSHIELD, EM_REPLACESEL, EM_SETLIMITTEXT, EM_SETSEL, ICC_BAR_CLASSES, ICC_PROGRESS_CLASS, ICC_STANDARD_CLASSES,
    INITCOMMONCONTROLSEX, InitCommonControlsEx, PBM_SETMARQUEE, PBM_SETPOS, PBM_SETRANGE32, PROGRESS_CLASSW, TBM_SETPAGESIZE, TBM_SETPOS,
    TBM_SETRANGEMAX, TBM_SETRANGEMIN, TBM_SETTICFREQ, TRACKBAR_CLASSW, WC_BUTTONW, WC_COMBOBOXW, WC_EDITW, WC_STATICW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BN_CLICKED, CBN_SELCHANGE, CREATESTRUCTW, CW_USEDEFAULT, CreateWindowExW, DBT_DEVNODES_CHANGED, DefWindowProcW,
    DispatchMessageW, EN_KILLFOCUS, FlashWindow, GA_ROOT, GWL_STYLE, GWLP_USERDATA, GetAncestor, GetForegroundWindow, GetMessageW,
    GetWindowLongPtrW, GetWindowRect, IDC_ARROW, IDI_APPLICATION, IDYES, IsDialogMessageW, KillTimer, LoadCursorW, LoadIconW,
    MB_DEFBUTTON2, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MB_YESNO, MINMAXINFO, MSG, PostMessageW, PostQuitMessage,
    RegisterClassExW, SB_BOTTOM, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetTimer, SetWindowLongPtrW, SetWindowPos, TranslateMessage,
    WM_ACTIVATE, WM_APP, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_CTLCOLORSTATIC, WM_DEVICECHANGE, WM_DPICHANGED, WM_GETMINMAXINFO,
    WM_GETTEXTLENGTH, WM_HSCROLL, WM_NCCREATE, WM_NCDESTROY, WM_SETFOCUS, WM_SIZE, WM_TIMER, WM_VSCROLL, WNDCLASSEXW, WS_CLIPCHILDREN,
    WS_EX_CLIENTEDGE, WS_EX_CONTROLPARENT, WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VSCROLL,
};

use super::model::{self, DiskChoice, Entry, Launch, Scale};
use super::win32::{
    BS_AUTOCHECKBOX, BST_CHECKED, CBS_DROPDOWNLIST, CBS_HASSTRINGS, ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, Font,
    PBS_MARQUEE, SS_ENDELLIPSIS, SS_NOPREFIX, TBM_GETPOS, TBS_AUTOTICKS, Window, confirm, instance, message_box, open_address, open_file,
    prepare_shell, run_elevated, scale_override, wide,
};
use super::worker::{self, DiscJob, Event, Fetched, Finish, ImageJob, Job, Outcome, Sink};
use super::{document, fetch};
use crate::isos::{self, Disc};
use crate::platform::is_elevated;
use crate::script::check::Severity;
use crate::script::requirements::{Kind, Requirement};
use crate::session::Loaded;
use crate::wim::{self, Architecture};
use crate::{feed, images};

const CLASS: &str = "WoaDeployerMain";
const TITLE: &str = "WOA Deployer";

/// Posted by other threads; `lparam` is a boxed [`Event`].
const WM_EVENT: u32 = WM_APP + 1;
/// Fires a little after devices came or went, to read the disks once they have settled.
const TIMER_DISKS: usize = 1;

// Control identifiers. Accessibility tools and the tests know the controls by these.
const ID_DEVICES: i32 = 101;
const ID_UPDATE: i32 = 102;
const ID_OPEN: i32 = 103;
const ID_DESCRIPTION: i32 = 104;
const ID_DRY_RUN: i32 = 105;
const ID_DEPLOY: i32 = 106;
const ID_OFFLINE: i32 = 107;
const ID_LOG: i32 = 108;
const ID_PROGRESS: i32 = 109;
const ID_STATUS: i32 = 110;
const ID_DEVICE_LABEL: i32 = 111;
/// The controls of requirement `n` are numbered from `ID_FIELDS + 10 * n`.
const ID_FIELDS: i32 = 1000;

const LABEL_UPDATE: &str = "&Update device list";
const LABEL_OPEN: &str = "&Open script\u{2026}";
const LABEL_DRY_RUN: &str = "Dry &run";
const LABEL_DEPLOY: &str = "De&ploy";
const LABEL_OFFLINE: &str = "Dry run &without network lookups";
const LABEL_REFRESH: &str = "Re&fresh";
const LABEL_BROWSE: &str = "&Browse\u{2026}";
const LABEL_FETCH: &str = "Fe&tch image\u{2026}";
/// What the same button says while an image is being fetched.
const LABEL_STOP: &str = "S&top fetching";
const LABEL_IMAGE: &str = "&Image in the file:";

const HINT_START: &str = "Choose a device, or open a script file. Then fill in what the script needs and press Dry run: \
                          it lists every step the script would take and changes nothing.";
const HINT_NO_FEED: &str = "The device list has not been downloaded yet. Press \u{201c}Update device list\u{201d} to get it, \
                            or \u{201c}Open script\u{2026}\u{201d} to use a script file.";
const HINT_READY: &str = "Fill in what the script needs, then press Dry run: it lists every step the script would take \
                          and changes nothing. Deploy does it for real, after asking.";

/// The controls that are always there.
struct Controls {
    device_label: Window,
    devices: Window,
    update: Window,
    open: Window,
    description: Window,
    dry_run: Window,
    deploy: Window,
    offline: Window,
    log: Window,
    progress: Window,
    status: Window,
}

/// The file an image list was read from, and what was in it.
#[derive(Default)]
struct Listed {
    path: String,
    images: Vec<wim::Image>,
}

/// The controls for one kind of requirement.
enum Input {
    Disk { list: Window, refresh: Window },
    Image { path: Window, browse: Window, fetch: Window, image_label: Window, images: Window, listed: RefCell<Listed> },
    Slider { slider: Window, value: Window, scale: Scale },
    Number { edit: Window },
}

/// One requirement of the script, with the controls that collect it.
struct Field {
    requirement: Requirement,
    label: Window,
    input: Input,
}

impl Field {
    fn windows(&self) -> Vec<Window> {
        let mut windows = vec![self.label];
        match &self.input {
            Input::Disk { list, refresh } => windows.extend([*list, *refresh]),
            Input::Image { path, browse, fetch, image_label, images, .. } => {
                windows.extend([*path, *browse, *fetch, *image_label, *images])
            }
            Input::Slider { slider, value, .. } => windows.extend([*slider, *value]),
            Input::Number { edit } => windows.push(*edit),
        }
        windows
    }
}

/// An image that is being fetched.
struct Fetching {
    /// The requirement whose field asked for it, and gets it.
    key: String,
    stop: Stop,
}

/// The script that is selected.
struct Selected {
    path: PathBuf,
    /// It parsed and passed the checks, so it can be run.
    usable: bool,
    needs_elevation: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Busy {
    Idle,
    Feed,
    Fetch,
    DryRun,
    Deploy,
}

/// What the fields hold, ready to be run.
struct Collected {
    settings: Vec<(String, String)>,
    simulate: Option<String>,
    notes: Vec<String>,
    /// The image files named, each with the box it was typed in.
    images: Vec<(String, Window)>,
}

/// What a click on one of a field's controls asks for.
enum Action {
    RefreshDisks,
    Chosen,
    Browse(usize),
    Fetch(usize),
    PathEdited(usize),
}

struct App {
    hwnd: Cell<Window>,
    dpi: Cell<u32>,
    launch: Launch,
    feed_dir: PathBuf,
    controls: OnceCell<Controls>,
    font: RefCell<Font>,
    entries: RefCell<Vec<Entry>>,
    script: RefCell<Option<Selected>>,
    fields: RefCell<Vec<Field>>,
    disks: RefCell<Vec<DiskChoice>>,
    /// The last value of every field by requirement name, so values survive
    /// a change of device and a restart with administrator rights.
    remembered: RefCell<BTreeMap<String, String>>,
    busy: Cell<Busy>,
    marquee: Cell<bool>,
    /// Smallest client height at which nothing overlaps.
    min_height: Cell<i32>,
    /// Start deploying as soon as the disks are known (`--deploy`).
    deploy_when_ready: Cell<bool>,
    /// Devices came or went while a script was running.
    disks_stale: Cell<bool>,
    /// What the window for choosing an image to fetch showed last.
    chooser: Rc<RefCell<fetch::Memory>>,
    fetching: RefCell<Option<Fetching>>,
    /// The fetch has been asked to stop and has not ended yet.
    stopping: Cell<bool>,
    /// Close the window as soon as the fetch has ended.
    close_when_stopped: Cell<bool>,
    /// The control that had the keyboard when another window came to the front.
    focus: Cell<Window>,
}

/// Show the window and run until it is closed. Returns the exit code.
pub fn run(launch: Launch) -> i32 {
    // SAFETY: plain Win32 start-up calls with valid arguments; the message
    // loop below owns `message`. The application state is handed to the
    // window, which frees it when it is destroyed.
    unsafe {
        let classes = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_STANDARD_CLASSES | ICC_PROGRESS_CLASS | ICC_BAR_CLASSES,
        };
        InitCommonControlsEx(&classes);

        let class_name = wide(CLASS);
        let mut class: WNDCLASSEXW = std::mem::zeroed();
        class.cbSize = size_of::<WNDCLASSEXW>() as u32;
        class.lpfnWndProc = Some(procedure);
        class.hInstance = instance();
        class.hIcon = LoadIconW(null_mut(), IDI_APPLICATION);
        class.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
        class.hbrBackground = GetSysColorBrush(COLOR_BTNFACE);
        class.lpszClassName = class_name.as_ptr();
        RegisterClassExW(&class);
        document::register();
        fetch::register();
        prepare_shell();

        let feed_dir = launch.feed.clone().unwrap_or_else(feed::default_dir);
        let remembered = launch.settings.iter().cloned().collect();
        let app = Box::into_raw(Box::new(App {
            hwnd: Cell::new(Window::NONE),
            dpi: Cell::new(96),
            deploy_when_ready: Cell::new(launch.deploy),
            launch,
            feed_dir,
            controls: OnceCell::new(),
            font: RefCell::new(Font(null_mut())),
            entries: RefCell::default(),
            script: RefCell::new(None),
            fields: RefCell::default(),
            disks: RefCell::default(),
            remembered: RefCell::new(remembered),
            busy: Cell::new(Busy::Idle),
            marquee: Cell::new(false),
            min_height: Cell::new(0),
            disks_stale: Cell::new(false),
            chooser: Rc::default(),
            fetching: RefCell::new(None),
            stopping: Cell::new(false),
            close_when_stopped: Cell::new(false),
            focus: Cell::new(Window::NONE),
        }));

        let title = wide(&if is_elevated() { format!("{TITLE} (Administrator)") } else { TITLE.to_string() });
        let hwnd = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            null_mut(),
            null_mut(),
            instance(),
            app.cast(),
        );
        if hwnd.is_null() {
            drop(Box::from_raw(app));
            return 1;
        }
        Window(hwnd).show(true);

        let mut message: MSG = std::mem::zeroed();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            // Tab, arrow keys and mnemonics, in whichever of our windows has the focus.
            let top = GetAncestor(message.hwnd, GA_ROOT);
            if !top.is_null() && IsDialogMessageW(top, &message) != 0 {
                continue;
            }
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        // The window is gone and no handler is running any more.
        drop(Box::from_raw(app));
        message.wParam as i32
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: the pointer stored with the window is the box made in `run`,
    // which frees it only after the message loop has ended. Only shared
    // references are made from it, on the one thread that owns the window.
    unsafe {
        if message == WM_NCCREATE {
            let app = (*(lparam as *const CREATESTRUCTW)).lpCreateParams as *const App;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, app as isize);
            (*app).hwnd.set(Window(hwnd));
            return DefWindowProcW(hwnd, message, wparam, lparam);
        }
        let app = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const App;
        if app.is_null() {
            return DefWindowProcW(hwnd, message, wparam, lparam);
        }
        if message == WM_NCDESTROY {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            PostQuitMessage(0);
            return 0;
        }
        // A panic must not unwind into Windows. Say so once and carry on, so
        // that a script running on another thread is not cut off half way.
        match catch_unwind(AssertUnwindSafe(|| (*app).handle(message, wparam, lparam))) {
            Ok(Some(result)) => result,
            Ok(None) => DefWindowProcW(hwnd, message, wparam, lparam),
            Err(_) => {
                static TOLD: AtomicBool = AtomicBool::new(false);
                if !TOLD.swap(true, Ordering::Relaxed) {
                    let text = "Something went wrong inside the program. A script that is running will continue.";
                    message_box(Window(hwnd), TITLE, text, MB_OK | MB_ICONERROR);
                }
                DefWindowProcW(hwnd, message, wparam, lparam)
            }
        }
    }
}

impl App {
    fn controls(&self) -> &Controls {
        self.controls.get().expect("the controls are created with the window")
    }

    /// Device-independent pixels to real ones.
    fn px(&self, dip: i32) -> i32 {
        dip * self.dpi.get() as i32 / 96
    }

    fn idle(&self) -> bool {
        self.busy.get() == Busy::Idle
    }

    /// Where other threads send their events: posted to this window.
    fn sink(&self) -> Sink {
        let target = self.hwnd.get().0 as isize;
        Arc::new(move |event| {
            let event = Box::into_raw(Box::new(event));
            // SAFETY: posting to a window that is gone fails, in which case
            // the event is taken back and dropped here.
            unsafe {
                if PostMessageW(target as HWND, WM_EVENT, 0, event as isize) == 0 {
                    drop(Box::from_raw(event));
                }
            }
        })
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
                    info.ptMinTrackSize.x = self.px(600) + frame.0;
                    info.ptMinTrackSize.y = self.min_height.get().max(self.px(360)) + frame.1;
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
                self.on_command(Window(lparam as HWND), (wparam >> 16) as u32 & 0xffff);
                Some(0)
            }
            WM_HSCROLL => {
                self.on_slider(Window(lparam as HWND));
                Some(0)
            }
            WM_DEVICECHANGE if wparam == DBT_DEVNODES_CHANGED as usize => {
                // Plugging in a phone sends a burst of these; wait for it to pass.
                // SAFETY: the timer belongs to this window and is killed in WM_TIMER.
                unsafe { SetTimer(self.hwnd.get().0, TIMER_DISKS, 800, None) };
                None
            }
            WM_TIMER if wparam == TIMER_DISKS => {
                // SAFETY: stops the timer started above.
                unsafe { KillTimer(self.hwnd.get().0, TIMER_DISKS) };
                if self.idle() {
                    worker::read_disks(self.sink());
                } else {
                    self.disks_stale.set(true);
                }
                Some(0)
            }
            WM_EVENT => {
                // SAFETY: only `sink` posts this message, with a box it has given up.
                let event = unsafe { Box::from_raw(lparam as *mut Event) };
                self.on_event(*event);
                Some(0)
            }
            // The log is a read-only text box, which asks for its colours as
            // if it were a label. Make it white like any other text.
            WM_CTLCOLORSTATIC if self.controls.get().is_some_and(|c| c.log.0 == lparam as HWND) => {
                // SAFETY: for this message `wparam` is the device context to draw with.
                unsafe {
                    SetBkColor(wparam as HDC, GetSysColor(COLOR_WINDOW));
                    Some(GetSysColorBrush(COLOR_WINDOW) as LRESULT)
                }
            }
            // Windows gives the keyboard to the window itself when it comes
            // back to the front; hand it on to the control that had it before.
            WM_ACTIVATE => {
                let focused = Window::focused();
                if wparam & 0xffff == 0 && focused.is_inside(self.hwnd.get()) {
                    self.focus.set(focused);
                }
                None
            }
            WM_SETFOCUS if self.focus.get().is_inside(self.hwnd.get()) => {
                self.focus.get().focus();
                Some(0)
            }
            WM_CLOSE => {
                let ask = |text: &str| message_box(self.hwnd.get(), TITLE, text, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES;
                let leave = match self.busy.get() {
                    Busy::Deploy => {
                        ask("A deployment is running. Closing now stops it half way and can leave the device unable to start.\n\n\
                         Close anyway?")
                    }
                    // Asked to close a second time while it is stopping: do not insist on waiting.
                    Busy::Fetch if !self.close_when_stopped.get() => {
                        let yes = ask("An image is being fetched. Stop fetching and close?\n\n\
                                       What was downloaded is kept: fetching the same build again continues from there.");
                        if yes && self.busy.get() == Busy::Fetch {
                            // Let it end tidily; the window closes when it has (see `fetched`).
                            self.close_when_stopped.set(true);
                            self.stop_fetching();
                            false
                        } else {
                            yes
                        }
                    }
                    _ => true,
                };
                if leave {
                    self.hwnd.get().destroy();
                }
                Some(0)
            }
            _ => None,
        }
    }

    // --- building the window ------------------------------------------------

    fn create(&self) {
        let hwnd = self.hwnd.get();
        self.dpi.set(scale_override().unwrap_or_else(|| hwnd.dpi()));
        let tab = WS_TABSTOP;
        let list = CBS_DROPDOWNLIST | CBS_HASSTRINGS | WS_VSCROLL | tab;
        let log_style = ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL | WS_VSCROLL | tab;
        let controls = Controls {
            device_label: Window::child(hwnd, WC_STATICW, "&Device:", 0, 0, ID_DEVICE_LABEL),
            devices: Window::child(hwnd, WC_COMBOBOXW, "", list, 0, ID_DEVICES),
            update: Window::child(hwnd, WC_BUTTONW, LABEL_UPDATE, tab, 0, ID_UPDATE),
            open: Window::child(hwnd, WC_BUTTONW, LABEL_OPEN, tab, 0, ID_OPEN),
            description: Window::child(hwnd, WC_STATICW, "", SS_NOPREFIX, 0, ID_DESCRIPTION),
            dry_run: Window::child(hwnd, WC_BUTTONW, LABEL_DRY_RUN, tab, 0, ID_DRY_RUN),
            deploy: Window::child(hwnd, WC_BUTTONW, LABEL_DEPLOY, tab, 0, ID_DEPLOY),
            offline: Window::child(hwnd, WC_BUTTONW, LABEL_OFFLINE, BS_AUTOCHECKBOX | tab, 0, ID_OFFLINE),
            log: Window::child(hwnd, WC_EDITW, "", log_style, WS_EX_CLIENTEDGE, ID_LOG),
            progress: Window::child(hwnd, PROGRESS_CLASSW, "", 0, 0, ID_PROGRESS),
            status: Window::child(hwnd, WC_STATICW, "", SS_NOPREFIX | SS_ENDELLIPSIS, 0, ID_STATUS),
        };
        controls.log.send(EM_SETLIMITTEXT, 0, 0);
        controls.progress.send(PBM_SETRANGE32, 0, 1000);
        let _ = self.controls.set(controls);
        self.apply_font();

        // SAFETY: sizes the window for the monitor it opened on.
        unsafe { SetWindowPos(hwnd.0, null_mut(), 0, 0, self.px(780), self.px(660), SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE) };

        let feed = feed::load(&self.feed_dir).map(|devices| model::feed_entries(&devices, &self.feed_dir));
        let have_feed = feed.is_ok();
        *self.entries.borrow_mut() = feed.unwrap_or_default();
        match self.launch.script.clone() {
            Some(script) => self.choose_script(&script),
            None => {
                self.show_entries(None);
                self.select_script(None);
                self.log(if have_feed { HINT_START } else { HINT_NO_FEED });
            }
        }
        self.set_status("Ready.");
        worker::read_disks(self.sink());
    }

    /// Give every control the dialog font for the current scale.
    fn apply_font(&self) {
        let font = Font::message(self.dpi.get());
        if let Some(c) = self.controls.get() {
            for window in
                [c.device_label, c.devices, c.update, c.open, c.description, c.dry_run, c.deploy, c.offline, c.log, c.progress, c.status]
            {
                window.set_font(&font);
            }
        }
        for field in self.fields.borrow().iter() {
            field.windows().into_iter().for_each(|window| window.set_font(&font));
        }
        // The previous font is deleted here, now that nothing uses it.
        *self.font.borrow_mut() = font;
    }

    /// Put every control where it belongs for the current window size, and
    /// in the order the Tab key should visit them.
    fn layout(&self) {
        let Some(c) = self.controls.get() else { return };
        let (Ok(font), Ok(fields)) = (self.font.try_borrow(), self.fields.try_borrow()) else { return };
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
        let wrapped = |text: &str| font.measure(hwnd, text, Some(inner)).1.max(line);

        let mut previous = Window::NONE;
        let mut put = |window: Window, x: i32, y: i32, w: i32, h: i32| {
            window.place(previous, x, y, w, h);
            previous = window;
        };
        // A drop-down list is as tall as its font makes it; the height given is for its list.
        let drop = px(400);
        let mut y = margin;

        let (label, update, open) = (text_width("Device:") + px(8), button_width(LABEL_UPDATE), button_width(LABEL_OPEN));
        put(c.device_label, margin, y + (button - line) / 2, label, line);
        put(c.devices, margin + label, y + (button - row) / 2, inner - label - update - open - 2 * gap, drop);
        put(c.update, right - open - gap - update, y, update, button);
        put(c.open, right - open, y, open, button);
        y += button + gap / 2;

        let description = wrapped(&c.description.text());
        put(c.description, margin, y, inner, description);
        y += description + gap + px(4);

        for field in fields.iter() {
            let label = wrapped(&field.requirement.description);
            put(field.label, margin, y, inner, label);
            y += label + px(4);
            match &field.input {
                Input::Disk { list, refresh } => {
                    let refresh_width = button_width(LABEL_REFRESH);
                    put(*list, margin, y + (button - row) / 2, inner - refresh_width - gap, drop);
                    put(*refresh, right - refresh_width, y, refresh_width, button);
                    y += button;
                }
                Input::Image { path, browse, fetch, image_label, images, .. } => {
                    // The button for fetching says something else while it fetches; it is as wide as the wider.
                    let (browse_width, fetch_width) = (button_width(LABEL_BROWSE), button_width(LABEL_FETCH).max(button_width(LABEL_STOP)));
                    put(*path, margin, y + (button - row) / 2, inner - browse_width - fetch_width - 2 * gap, row);
                    put(*browse, right - fetch_width - gap - browse_width, y, browse_width, button);
                    put(*fetch, right - fetch_width, y, fetch_width, button);
                    y += button + px(6);
                    let label = text_width(LABEL_IMAGE) + px(8);
                    put(*image_label, margin, y + (row - line) / 2, label, line);
                    put(*images, margin + label, y, inner - label, drop);
                    y += row;
                }
                Input::Slider { slider, value, .. } => {
                    // The track is inset in its control; shift it so it lines up with the rest.
                    let (track, number, inset) = (px(30), px(170), px(6));
                    let length = (inner - number - gap).min(px(420));
                    put(*slider, margin - inset, y, length + inset, track);
                    put(*value, margin + length + gap, y + (track - line) / 2 - px(3), number, line);
                    y += track;
                }
                Input::Number { edit } => {
                    put(*edit, margin, y, px(140), row);
                    y += row;
                }
            }
            y += gap + px(6);
        }

        let (dry_run, deploy) = (button_width(LABEL_DRY_RUN), button_width(LABEL_DEPLOY) + px(18));
        put(c.dry_run, margin, y, dry_run, button);
        put(c.deploy, margin + dry_run + gap, y, deploy, button);
        let offline_x = margin + dry_run + deploy + 2 * gap + px(10);
        put(c.offline, offline_x, y + (button - row) / 2, (text_width(LABEL_OFFLINE) + px(28)).min(right - offline_x), row);
        y += button + gap;

        let bar = px(14);
        let status_y = height - margin - line;
        let bar_y = status_y - px(6) - bar;
        put(c.log, margin, y, inner, (bar_y - gap - y).max(0));
        put(c.progress, margin, bar_y, inner, bar);
        put(c.status, margin, status_y, inner, line);
        self.min_height.set(y + px(120) + gap + bar + px(6) + line + margin);
    }

    /// Grow the window if what it holds no longer fits.
    fn fit(&self) {
        let hwnd = self.hwnd.get();
        let (_, height) = hwnd.client_size();
        let missing = self.min_height.get() - height;
        if height > 0 && missing > 0 {
            let mut outer = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            // SAFETY: `outer` is a live output; the window only grows downwards.
            unsafe {
                GetWindowRect(hwnd.0, &mut outer);
                let (width, height) = (outer.right - outer.left, outer.bottom - outer.top + missing);
                SetWindowPos(hwnd.0, null_mut(), 0, 0, width, height, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
    }

    // --- the log, the status line and the progress bar -------------------------

    fn log(&self, text: &str) {
        let log = self.controls().log;
        let end = log.send(WM_GETTEXTLENGTH, 0, 0);
        log.send(EM_SETSEL, end as usize, end);
        log.send_text(EM_REPLACESEL, 0, &model::edit_text(&format!("{text}\n")));
        log.send(WM_VSCROLL, SB_BOTTOM as usize, 0);
    }

    fn clear_log(&self) {
        self.controls().log.set_text("");
    }

    fn set_status(&self, text: &str) {
        self.controls().status.set_text(text.lines().next().unwrap_or_default());
    }

    /// `None` empties the bar, `Some(None)` shows that something is going on
    /// without saying how far along it is, `Some(Some(f))` shows a fraction.
    fn set_progress(&self, progress: Option<Option<f64>>) {
        let bar = self.controls().progress;
        let marquee = progress == Some(None);
        if marquee != self.marquee.get() {
            self.marquee.set(marquee);
            // SAFETY: reads and rewrites the style bits of a control this window owns.
            unsafe {
                let style = GetWindowLongPtrW(bar.0, GWL_STYLE);
                let style = if marquee { style | PBS_MARQUEE as isize } else { style & !(PBS_MARQUEE as isize) };
                SetWindowLongPtrW(bar.0, GWL_STYLE, style);
            }
            bar.send(PBM_SETMARQUEE, marquee.into(), 30);
        }
        if !marquee {
            let position = progress.flatten().map_or(0.0, |fraction| fraction.clamp(0.0, 1.0) * 1000.0);
            bar.send(PBM_SETPOS, position as usize, 0);
        }
    }

    fn set_busy(&self, busy: Busy) {
        self.busy.set(busy);
        self.update_enabled();
        if busy == Busy::Idle {
            self.set_progress(None);
            if self.disks_stale.take() {
                worker::read_disks(self.sink());
            }
        } else {
            self.set_progress(Some(None));
        }
    }

    /// Nothing can be changed while something is running, and a script that
    /// has errors cannot be run.
    fn update_enabled(&self) {
        let c = self.controls();
        let idle = self.idle();
        let usable = self.script.borrow().as_ref().is_some_and(|script| script.usable);
        for window in [c.devices, c.update, c.open, c.offline] {
            window.enable(idle);
        }
        for window in [c.dry_run, c.deploy] {
            window.enable(idle && usable);
        }
        if let Ok(fields) = self.fields.try_borrow() {
            let fetching = self.fetching.try_borrow().ok().and_then(|fetching| fetching.as_ref().map(|fetching| fetching.key.clone()));
            for field in fields.iter() {
                field.windows().into_iter().skip(1).for_each(|window| window.enable(idle));
                // The button that started a fetch is the one that stops it.
                if let Input::Image { fetch, .. } = &field.input {
                    let this = fetching.as_deref() == Some(field.requirement.key.as_str());
                    let label = if this { LABEL_STOP } else { LABEL_FETCH };
                    if fetch.text() != label {
                        fetch.set_text(label);
                    }
                    fetch.enable(idle || (this && !self.stopping.get()));
                }
            }
        }
    }

    // --- the device list and the selected script -------------------------------

    /// Fill the device list from `entries` and select the one for `script`.
    fn show_entries(&self, script: Option<&Path>) {
        let entries = self.entries.borrow();
        let labels: Vec<String> = entries.iter().map(|entry| entry.label.clone()).collect();
        let selected = script.and_then(|script| entries.iter().position(|entry| model::same_path(&entry.script, script)));
        self.controls().devices.set_items(&labels, selected);
    }

    /// Select `script`, adding it to the device list if it is not from the feed.
    fn choose_script(&self, script: &Path) {
        let script = std::path::absolute(script).unwrap_or_else(|_| script.to_path_buf());
        {
            let mut entries = self.entries.borrow_mut();
            if !entries.iter().any(|entry| model::same_path(&entry.script, &script)) {
                entries.push(model::file_entry(&script));
            }
        }
        self.show_entries(Some(&script));
        self.select_script(Some(&script));
    }

    /// Load `script` and show the fields for what it needs.
    fn select_script(&self, script: Option<&Path>) {
        let c = self.controls();
        self.clear_log();
        let mut requirements = Vec::new();
        let selected = script.map(|path| {
            let mut selected = Selected { path: path.to_path_buf(), usable: false, needs_elevation: false };
            match Loaded::open(path) {
                Err(error) => self.log(&format!("error: {error}")),
                Ok(loaded) => {
                    // Values given on the command line count as supplied, as they do there.
                    let given: Vec<String> = self.launch.settings.iter().map(|(name, _)| name.clone()).collect();
                    let diagnostics = loaded.diagnostics(&given);
                    for diagnostic in &diagnostics {
                        let kind = if diagnostic.severity == Severity::Error { "error" } else { "warning" };
                        self.log(&format!("{}: {kind}: {}", loaded.source.locate(diagnostic.pos), diagnostic.message));
                    }
                    selected.usable = diagnostics.iter().all(|diagnostic| diagnostic.severity != Severity::Error);
                    selected.needs_elevation = loaded.needs_elevation();
                    if selected.usable {
                        requirements = loaded.requirements;
                        self.log(HINT_READY);
                    } else {
                        self.log("This script has errors and cannot be run.");
                    }
                }
            }
            selected
        });

        let description = match &selected {
            None => String::new(),
            Some(selected) => {
                let entries = self.entries.borrow();
                entries
                    .iter()
                    .find(|entry| model::same_path(&entry.script, &selected.path))
                    .map(|entry| entry.description.clone())
                    .unwrap_or_default()
            }
        };
        c.description.set_text(&description);
        // The shield tells the user that Deploy will ask for administrator rights.
        let shield = selected.as_ref().is_some_and(|selected| selected.needs_elevation) && !is_elevated();
        c.deploy.send(BCM_SETSHIELD, 0, shield.into());
        *self.script.borrow_mut() = selected;
        self.rebuild_fields(&requirements);
        self.update_enabled();
        self.layout();
        self.fit();
    }

    // --- the fields for what a script needs -------------------------------------

    /// Note what every field holds, so that it can be put back later.
    fn remember(&self) {
        let Ok(fields) = self.fields.try_borrow() else { return };
        let disks = self.disks.borrow();
        let mut remembered = self.remembered.borrow_mut();
        for field in fields.iter() {
            let key = field.requirement.key.clone();
            match &field.input {
                // An empty list has not been filled yet; it says nothing about the choice.
                Input::Disk { .. } if disks.is_empty() => None,
                Input::Disk { list, .. } => match list.selected().and_then(|index| disks.get(index)) {
                    Some(choice) => remembered.insert(key, choice.key()),
                    None => remembered.remove(&key),
                },
                Input::Image { path, images, listed, .. } => {
                    if let Some(image) = images.selected().and_then(|index| listed.borrow().images.get(index).map(|image| image.index)) {
                        remembered.insert(format!("{key}Index"), image.to_string());
                    }
                    remembered.insert(key, path.text())
                }
                Input::Slider { slider, scale, .. } => {
                    remembered.insert(key, scale.text(scale.value(slider.send(TBM_GETPOS, 0, 0) as i32)))
                }
                Input::Number { edit } => remembered.insert(key, edit.text()),
            };
        }
    }

    fn recall(&self, key: &str) -> Option<String> {
        self.remembered.borrow().get(key).cloned()
    }

    /// Replace the fields with ones for `requirements`, keeping the values of
    /// requirements that have the same name as before.
    fn rebuild_fields(&self, requirements: &[Requirement]) {
        self.remember();
        // Take the old fields out before destroying their controls: a control
        // that loses the focus as it goes sends a last notification.
        let old = self.fields.take();
        old.iter().flat_map(Field::windows).for_each(Window::destroy);

        let hwnd = self.hwnd.get();
        let tab = WS_TABSTOP;
        let list_style = CBS_DROPDOWNLIST | CBS_HASSTRINGS | WS_VSCROLL | tab;
        let mut fields = Vec::new();
        for (number, requirement) in requirements.iter().enumerate() {
            let id = ID_FIELDS + 10 * number as i32;
            let label = Window::child(hwnd, WC_STATICW, &requirement.description, SS_NOPREFIX, 0, id);
            let input = match (&requirement.kind, Scale::of(&requirement.kind)) {
                (Kind::Disk, _) => Input::Disk {
                    list: Window::child(hwnd, WC_COMBOBOXW, "", list_style, 0, id + 1),
                    refresh: Window::child(hwnd, WC_BUTTONW, LABEL_REFRESH, tab, 0, id + 2),
                },
                (Kind::WimFile, _) => {
                    let path = Window::child(hwnd, WC_EDITW, "", ES_AUTOHSCROLL | tab, WS_EX_CLIENTEDGE, id + 1);
                    path.set_text(
                        &self.recall(&requirement.key).or_else(|| self.recall(&format!("{}Path", requirement.key))).unwrap_or_default(),
                    );
                    Input::Image {
                        path,
                        browse: Window::child(hwnd, WC_BUTTONW, LABEL_BROWSE, tab, 0, id + 2),
                        fetch: Window::child(hwnd, WC_BUTTONW, LABEL_FETCH, tab, 0, id + 5),
                        image_label: Window::child(hwnd, WC_STATICW, LABEL_IMAGE, 0, 0, id + 3),
                        images: Window::child(hwnd, WC_COMBOBOXW, "", list_style, 0, id + 4),
                        listed: RefCell::default(),
                    }
                }
                (_, Some((scale, default))) => {
                    let value =
                        self.recall(&requirement.key).and_then(|text| text.trim().replace(',', ".").parse::<f64>().ok()).unwrap_or(default);
                    let position = scale.position(value);
                    let slider = Window::child(hwnd, TRACKBAR_CLASSW, "", TBS_AUTOTICKS | tab, 0, id + 1);
                    let page = (scale.positions() / 10).max(1) as isize;
                    slider.send(TBM_SETRANGEMIN, 0, 0);
                    slider.send(TBM_SETRANGEMAX, 0, scale.positions() as isize);
                    slider.send(TBM_SETPAGESIZE, 0, page);
                    slider.send(TBM_SETTICFREQ, page as usize, 0);
                    slider.send(TBM_SETPOS, 1, position as isize);
                    let value = Window::child(hwnd, WC_STATICW, &scale.caption(scale.value(position)), SS_NOPREFIX, 0, id + 2);
                    Input::Slider { slider, value, scale }
                }
                (kind, None) => {
                    let default = match kind {
                        Kind::Int { default, .. } => default.to_string(),
                        Kind::Double { default, .. } => default.to_string(),
                        _ => String::new(),
                    };
                    let edit = Window::child(hwnd, WC_EDITW, "", ES_AUTOHSCROLL | tab, WS_EX_CLIENTEDGE, id + 1);
                    edit.set_text(&self.recall(&requirement.key).unwrap_or(default));
                    Input::Number { edit }
                }
            };
            fields.push(Field { requirement: requirement.clone(), label, input });
        }
        {
            let font = self.font.borrow();
            fields.iter().flat_map(Field::windows).for_each(|window| window.set_font(&font));
        }
        *self.fields.borrow_mut() = fields;
        self.fill_disks();
        let fields = self.fields.borrow();
        for field in fields.iter() {
            self.list_images(field);
        }
    }

    /// Show the current disks in every disk list, keeping each list's choice
    /// if that disk is still there.
    fn fill_disks(&self) {
        let Ok(fields) = self.fields.try_borrow() else { return };
        let disks = self.disks.borrow();
        let labels: Vec<String> = disks.iter().map(DiskChoice::label).collect();
        for field in fields.iter() {
            let Input::Disk { list, .. } = &field.input else { continue };
            let wanted = self.recall(&field.requirement.key);
            let selected = wanted.as_ref().and_then(|key| disks.iter().position(|choice| choice.key() == *key));
            list.set_items(&labels, selected);
            // A disk that went away is forgotten: whatever takes its number
            // later is another disk and has to be chosen on purpose.
            if selected.is_none() && !disks.is_empty() {
                self.remembered.borrow_mut().remove(&field.requirement.key);
            }
        }
    }

    /// Read the list of images in the file a field names, and show it.
    fn list_images(&self, field: &Field) {
        let Input::Image { path, images, listed, .. } = &field.input else { return };
        let file = clean_path(&path.text());
        let wanted = self.recall(&format!("{}Index", field.requirement.key)).and_then(|index| index.trim().parse::<u32>().ok());
        let found = if file.is_empty() { Ok(Vec::new()) } else { wim::images(Path::new(&file)) };
        let found = found.unwrap_or_else(|error| {
            self.log(&format!("{error}. Image {} will be used.", wanted.unwrap_or(1)));
            Vec::new()
        });
        let labels: Vec<String> = found.iter().map(wim::Image::label).collect();
        let selected = found.iter().position(|image| Some(image.index) == wanted).or(if found.is_empty() { None } else { Some(0) });
        images.set_items(&labels, selected);
        *listed.borrow_mut() = Listed { path: file, images: found };
    }

    /// Gather what the fields hold. An error names what is missing and the
    /// control to go to.
    fn collect(&self) -> Result<Collected, (String, Window)> {
        let fields = self.fields.borrow();
        let disks = self.disks.borrow();
        let mut collected = Collected { settings: Vec::new(), simulate: None, notes: Vec::new(), images: Vec::new() };
        let mut covered: Vec<String> = Vec::new();
        let mut target_seen = false;
        for field in fields.iter() {
            let key = &field.requirement.key;
            let asked = &field.requirement.description;
            covered.push(key.clone());
            match &field.input {
                Input::Disk { list, .. } => {
                    let choice = list
                        .selected()
                        .and_then(|index| disks.get(index))
                        .ok_or_else(|| (format!("Choose a disk first.\n\n{asked}"), *list))?;
                    // The first disk a script asks for is the one it may change.
                    if !target_seen {
                        target_seen = true;
                        collected.simulate = choice.simulated.map(str::to_string);
                    }
                    collected.settings.push((key.clone(), choice.disk.number.to_string()));
                }
                Input::Image { path, images, listed, .. } => {
                    let file = clean_path(&path.text());
                    if file.is_empty() {
                        return Err((format!("Choose the Windows image first.\n\n{asked}"), *path));
                    }
                    if Path::new(&file).extension().is_some_and(|extension| extension.eq_ignore_ascii_case("iso")) {
                        let text = "That is a disc image, not a Windows image. Choose it with Browse\u{2026} and the Windows image is \
                                    taken out of it.";
                        return Err((text.to_string(), *path));
                    }
                    if listed.borrow().path != file {
                        self.list_images(field);
                    }
                    let listed = listed.borrow();
                    let index = match images.selected().and_then(|index| listed.images.get(index)) {
                        Some(image) => {
                            if let Some(architecture) = image.architecture.filter(|architecture| *architecture != Architecture::Arm64) {
                                collected.notes.push(format!(
                                    "Note:   image {} of {file} is for {architecture}. Windows on ARM devices need an ARM64 image.",
                                    image.index
                                ));
                            }
                            image.index
                        }
                        None => self.recall(&format!("{key}Index")).and_then(|index| index.trim().parse().ok()).unwrap_or(1),
                    };
                    covered.extend([format!("{key}Path"), format!("{key}Index")]);
                    collected.images.push((file.clone(), *path));
                    collected.settings.push((key.clone(), file));
                    collected.settings.push((format!("{key}Index"), index.to_string()));
                }
                Input::Slider { slider, scale, .. } => {
                    collected.settings.push((key.clone(), scale.text(scale.value(slider.send(TBM_GETPOS, 0, 0) as i32))));
                }
                Input::Number { edit } => {
                    let text = edit.text().trim().to_string();
                    if text.is_empty() {
                        return Err((format!("Enter a number first.\n\n{asked}"), *edit));
                    }
                    collected.settings.push((key.clone(), text));
                }
            }
        }
        // Values given on the command line that no field covers go along as they are.
        collected.settings.extend(self.launch.settings.iter().filter(|(name, _)| !covered.contains(name)).cloned());
        Ok(collected)
    }

    // --- what the controls do -----------------------------------------------------

    fn on_command(&self, source: Window, code: u32) {
        let c = self.controls();
        if code == BN_CLICKED && source == c.update {
            self.update_feed();
        } else if code == BN_CLICKED && source == c.open {
            self.open_script();
        } else if code == BN_CLICKED && source == c.dry_run {
            self.start(false);
        } else if code == BN_CLICKED && source == c.deploy {
            self.start(true);
        } else if code == CBN_SELCHANGE && source == c.devices {
            let script = c.devices.selected().and_then(|index| self.entries.borrow().get(index).map(|entry| entry.script.clone()));
            self.select_script(script.as_deref());
        } else if matches!(code, BN_CLICKED | CBN_SELCHANGE | EN_KILLFOCUS) {
            self.on_field_command(source, code);
        }
    }

    fn on_field_command(&self, source: Window, code: u32) {
        // Work out what was asked while looking at the fields, then let go of
        // them: some of the answers open a dialog or rebuild the lists.
        let action = {
            let Ok(fields) = self.fields.try_borrow() else { return };
            fields.iter().enumerate().find_map(|(index, field)| match &field.input {
                Input::Disk { refresh, .. } if source == *refresh && code == BN_CLICKED => Some(Action::RefreshDisks),
                Input::Disk { list, .. } if source == *list && code == CBN_SELCHANGE => Some(Action::Chosen),
                Input::Image { browse, .. } if source == *browse && code == BN_CLICKED => Some(Action::Browse(index)),
                Input::Image { fetch, .. } if source == *fetch && code == BN_CLICKED => Some(Action::Fetch(index)),
                Input::Image { path, .. } if source == *path && code == EN_KILLFOCUS => Some(Action::PathEdited(index)),
                Input::Image { images, .. } if source == *images && code == CBN_SELCHANGE => Some(Action::Chosen),
                _ => None,
            })
        };
        match action {
            Some(Action::RefreshDisks) => {
                self.remember();
                worker::read_disks(self.sink());
            }
            Some(Action::Chosen) => self.remember(),
            Some(Action::Browse(index)) => {
                let current = self.field_path(index).map(|path| PathBuf::from(clean_path(&path.text())));
                let folder = current.as_deref().and_then(Path::parent);
                let filters = [("Windows images and disc images (*.wim; *.esd; *.iso)", "*.wim;*.esd;*.iso"), ("All files", "*.*")];
                if let Some(file) = open_file(self.hwnd.get(), "Choose the Windows image, or a disc image that holds one", &filters, folder)
                {
                    if file.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("iso")) {
                        // A disc image is not an image a script can use; the Windows image has to be taken out of it first.
                        let keep = self.chooser.borrow().folder();
                        if let Some(key) = self.image_key(index) {
                            self.start_disc(key, &format!("the Windows image of {}", file.display()), Disc::File(file), &keep);
                        }
                    } else {
                        if let Some(path) = self.field_path(index) {
                            path.set_text(&file.display().to_string());
                        }
                        self.refresh_images(index);
                    }
                }
            }
            Some(Action::Fetch(index)) => match self.busy.get() {
                Busy::Fetch => self.stop_fetching(),
                Busy::Idle => self.fetch_image(index),
                _ => {}
            },
            Some(Action::PathEdited(index)) => self.refresh_images(index),
            None => {}
        }
    }

    // --- fetching an image ------------------------------------------------------------

    /// The requirement that image field `index` is for, if nothing else is going on.
    fn image_key(&self, index: usize) -> Option<String> {
        let key = self.fields.try_borrow().ok().and_then(|fields| {
            fields.get(index).filter(|field| matches!(field.input, Input::Image { .. })).map(|field| field.requirement.key.clone())
        });
        key.filter(|_| self.idle())
    }

    /// Say what is being fetched and for which field, and show that it has begun.
    /// Returns what stops it.
    fn begin_fetching(&self, key: String, what: &str) -> Stop {
        self.clear_log();
        self.log(&format!("Fetching {what}"));
        let stop = Stop::new();
        *self.fetching.borrow_mut() = Some(Fetching { key, stop: stop.clone() });
        self.set_status("Fetching the image\u{2026}");
        self.set_busy(Busy::Fetch);
        stop
    }

    /// Let the user choose a Windows image, fetch it, and put it in field `index`.
    fn fetch_image(&self, index: usize) {
        let Some(request) = fetch::choose(self.hwnd.get(), self.chooser.clone()) else { return };
        // Choosing took a while; make sure the field is still there to receive the image.
        let Some(key) = self.image_key(index) else { return };
        match request {
            fetch::Request::Build { build, language, edition, folder, fast } => {
                let folder = folder.join(images::folder_name(&build.id, &language.code, &edition.code));
                let what = format!("{}, {}, {}", model::build_name(&build.title, &build.build), language.name, edition.name);
                let stop = self.begin_fetching(key, &what);
                let job = ImageJob { id: build.id, language: language.code, edition: edition.code, folder, fast, stop };
                worker::fetch_image(self.sink(), job);
            }
            fetch::Request::Disc { release, file, folder } => {
                let what = format!("{release}, {}", file.language);
                self.start_disc(key, &what, Disc::Listed(file), &folder);
            }
        }
    }

    /// Get the Windows image of a disc image into its own folder under `keep`, for the field of requirement `key`.
    fn start_disc(&self, key: String, what: &str, disc: Disc, keep: &Path) {
        let folder = keep.join(isos::folder_name(&disc.name()));
        let look_in = images::download_folders(keep);
        let stop = self.begin_fetching(key, what);
        worker::fetch_disc(self.sink(), DiscJob { disc, folder, look_in, stop });
    }

    /// Ask the fetch to end. It does so soon after, and says so (see `fetched`).
    fn stop_fetching(&self) {
        let Some(stop) = self.fetching.borrow().as_ref().map(|fetching| fetching.stop.clone()) else { return };
        stop.request();
        self.stopping.set(true);
        self.set_status("Stopping\u{2026}");
        self.update_enabled();
    }

    fn fetched(&self, fetched: &Fetched) {
        let fetching = self.fetching.take();
        self.stopping.set(false);
        let closing = worker::fetch_closing(fetched);
        self.log(&format!("\n{closing}"));
        self.set_status(&closing);
        self.set_busy(Busy::Idle);
        let hwnd = self.hwnd.get();
        if self.close_when_stopped.get() {
            hwnd.destroy();
            return;
        }
        if let (Fetched::Done { image }, Some(fetching)) = (fetched, fetching) {
            let fields = self.fields.borrow();
            let field = fields.iter().find(|field| field.requirement.key == fetching.key);
            if let Some((field, Input::Image { path, .. })) = field.map(|field| (field, &field.input)) {
                path.set_text(&image.display().to_string());
                // Another file has other images; the old choice means nothing in it.
                self.remembered.borrow_mut().remove(&format!("{}Index", fetching.key));
                self.list_images(field);
            }
        }
        self.remember();
        // SAFETY: both calls accept any window handle.
        unsafe {
            if GetForegroundWindow() != hwnd.0 {
                FlashWindow(hwnd.0, 1);
            }
        }
    }

    /// The path box of field `index`, if it is an image field.
    fn field_path(&self, index: usize) -> Option<Window> {
        match &self.fields.try_borrow().ok()?.get(index)?.input {
            Input::Image { path, .. } => Some(*path),
            _ => None,
        }
    }

    /// List the images of field `index` again if its file has changed.
    fn refresh_images(&self, index: usize) {
        let Ok(fields) = self.fields.try_borrow() else { return };
        let Some(field) = fields.get(index) else { return };
        let Input::Image { path, listed, .. } = &field.input else { return };
        if listed.borrow().path != clean_path(&path.text()) {
            // Another file has other images; the old choice means nothing in it.
            self.remembered.borrow_mut().remove(&format!("{}Index", field.requirement.key));
            self.list_images(field);
        }
    }

    fn on_slider(&self, source: Window) {
        let Ok(fields) = self.fields.try_borrow() else { return };
        for field in fields.iter() {
            if let Input::Slider { slider, value, scale } = &field.input
                && *slider == source
            {
                value.set_text(&scale.caption(scale.value(slider.send(TBM_GETPOS, 0, 0) as i32)));
            }
        }
    }

    fn update_feed(&self) {
        if !self.idle() {
            return;
        }
        self.clear_log();
        self.set_status("Downloading the device list\u{2026}");
        self.set_busy(Busy::Feed);
        worker::update_feed(self.sink(), self.feed_dir.clone());
    }

    fn open_script(&self) {
        let current = self.script.borrow().as_ref().map(|script| script.path.clone());
        let folder = current.as_deref().and_then(Path::parent);
        let filters = [("Deployment scripts (*.txt)", "*.txt"), ("All files", "*.*")];
        if let Some(script) = open_file(self.hwnd.get(), "Open a deployment script", &filters, folder) {
            self.choose_script(&script);
        }
    }

    /// Start a dry run, or a real run when `execute` is set.
    fn start(&self, execute: bool) {
        if !self.idle() {
            return;
        }
        let Some((script, needs_elevation)) =
            self.script.borrow().as_ref().filter(|script| script.usable).map(|script| (script.path.clone(), script.needs_elevation))
        else {
            return;
        };
        let hwnd = self.hwnd.get();
        let collected = match self.collect() {
            Ok(collected) => collected,
            Err((message, control)) => {
                message_box(hwnd, TITLE, &message, MB_OK | MB_ICONINFORMATION);
                control.focus();
                return;
            }
        };
        self.remember();
        if execute && collected.simulate.is_some() {
            let text = "A made-up disk is only there for dry runs. To deploy, choose the disk of a real device.";
            message_box(hwnd, TITLE, text, MB_OK | MB_ICONINFORMATION);
            return;
        }
        // Better to hear about a mistyped path now than after Windows has
        // asked for administrator rights.
        if let Some((file, control)) = collected.images.iter().find(|(file, _)| execute && !Path::new(file).is_file()) {
            message_box(hwnd, TITLE, &format!("The image does not exist:\n\n{file}"), MB_OK | MB_ICONINFORMATION);
            control.focus();
            return;
        }
        if execute && needs_elevation && !is_elevated() {
            self.restart_elevated(script, collected.settings);
            return;
        }

        self.clear_log();
        for note in &collected.notes {
            self.log(note);
        }
        self.set_status(if execute { "Checking the script before deploying\u{2026}" } else { "Dry run in progress\u{2026}" });
        self.set_busy(if execute { Busy::Deploy } else { Busy::DryRun });
        let online = self.controls().offline.send(BM_GETCHECK, 0, 0) != BST_CHECKED;
        worker::run_script(self.sink(), Job { script, settings: collected.settings, execute, online, simulate: collected.simulate });
    }

    /// Changing disks takes administrator rights. Start this program again
    /// with them, set up as it is now, and let that copy do the deploying.
    fn restart_elevated(&self, script: PathBuf, settings: Vec<(String, String)>) {
        let launch = Launch { script: Some(script), feed: self.launch.feed.clone(), settings, deploy: true };
        let started =
            std::env::current_exe().is_ok_and(|program| run_elevated(self.hwnd.get(), &program, &model::command_line(&launch.arguments())));
        if started {
            self.hwnd.get().destroy();
        } else {
            self.log("\nDeploying needs administrator rights, and they were not given. Nothing was done.");
            self.set_status("Not started: administrator rights were not given.");
        }
    }

    // --- what comes back from the other threads --------------------------------------

    fn on_event(&self, event: Event) {
        match event {
            Event::Line(text) => self.log(&text),
            Event::Progress(fraction) => {
                if !self.idle() {
                    self.set_progress(Some(fraction));
                }
            }
            Event::Status(text) => {
                if !self.idle() && !self.stopping.get() {
                    self.set_status(&text);
                }
            }
            Event::Fetched(fetched) => self.fetched(&fetched),
            Event::Document { title, text } => document::show(self.hwnd.get(), &title, &text),
            // Only ever a page of the list of disc images. Where no browser
            // is to be opened (`WOA_DEPLOYER_NO_BROWSER`), the log has the address.
            Event::OpenPage(address) => {
                let wanted = address.starts_with("https://") && std::env::var_os("WOA_DEPLOYER_NO_BROWSER").is_none();
                if wanted && !open_address(self.hwnd.get(), &address) {
                    self.log("The page could not be opened; open the address above in a browser yourself.");
                }
            }
            Event::Confirm { heading, details, answer } => {
                self.set_progress(None);
                self.set_status("Waiting for your answer\u{2026}");
                let yes = confirm(self.hwnd.get(), TITLE, &heading, &details, "Deploy");
                if yes {
                    self.set_progress(Some(None));
                    self.set_status("Deploying. Do not disconnect the device.");
                }
                let _ = answer.send(yes);
            }
            Event::Disks(disks) => {
                self.remember();
                *self.disks.borrow_mut() = model::disk_choices(&disks);
                self.fill_disks();
                if self.deploy_when_ready.take() {
                    self.start(true);
                }
            }
            Event::Feed(result) => {
                match result {
                    Ok(devices) => {
                        self.log(&format!("The device list now holds {} device(s).", devices.len()));
                        self.set_status("The device list is up to date.");
                        let current = self.script.borrow().as_ref().map(|script| script.path.clone());
                        let mut entries = model::feed_entries(&devices, &self.feed_dir);
                        // A script opened from a file stays in the list.
                        if let Some(script) =
                            current.as_ref().filter(|script| !entries.iter().any(|entry| model::same_path(&entry.script, script)))
                        {
                            entries.push(model::file_entry(script));
                        }
                        *self.entries.borrow_mut() = entries;
                        self.show_entries(current.as_deref());
                        if current.is_some() {
                            // The script may have changed with the update.
                            self.select_script(current.as_deref());
                        }
                    }
                    Err(message) => {
                        self.log(&format!("error: {message}"));
                        self.set_status("The device list could not be downloaded.");
                    }
                }
                self.set_busy(Busy::Idle);
            }
            Event::Finished(finish) => self.finished(&finish),
        }
    }

    fn finished(&self, finish: &Finish) {
        let closing = worker::closing(finish);
        self.log(&format!("\n{closing}"));
        self.set_status(&closing);
        self.set_busy(Busy::Idle);
        // A real run has changed the disk, whether it finished or not.
        worker::read_disks(self.sink());

        let hwnd = self.hwnd.get();
        // SAFETY: both calls accept any window handle.
        unsafe {
            if GetForegroundWindow() != hwnd.0 {
                FlashWindow(hwnd.0, 1);
            }
        }
        if finish.execute {
            match &finish.outcome {
                Outcome::Done { .. } => {
                    message_box(hwnd, TITLE, &closing, MB_OK | MB_ICONINFORMATION);
                }
                Outcome::Failed(message) => {
                    message_box(hwnd, TITLE, message, MB_OK | MB_ICONERROR);
                }
                Outcome::Cancelled => {}
            }
        }
    }
}

/// A path as typed or pasted: without the quotes that "Copy as path" adds.
fn clean_path(text: &str) -> String {
    text.trim().trim_matches('"').trim().to_string()
}
