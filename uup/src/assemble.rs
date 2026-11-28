//! Making an image file out of the downloaded files of a build.
//!
//! The edition file lists every file of Windows by checksum; the contents
//! are in the other files, some of which are packages that have to be
//! unpacked first. Putting them together takes two tools that ship with
//! Windows: `expand.exe` unpacks the packages, and the imaging library
//! (`wimgapi.dll`, which DISM itself is built on) reads all the pieces and
//! writes the image. Nothing has to be downloaded or installed for it, and
//! no administrator rights are needed.
//!
//! The library is used for what it was found to do right. Written with LZX
//! compression or with none, the image of a real build came out with every
//! file intact; with XPRESS compression one did not, so that is not offered.
//! Taking a folder in as an image file needs administrator rights, so the
//! unpacked packages are written by [`crate::blobs`] instead.

use std::ffi::c_void;
use std::io::Read;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::blobs;
use crate::error::{Error, Result};
use crate::set::{Role, role};
use crate::stop::Stop;

windows_link::link!("wimgapi.dll" "system" fn WIMCreateFile(path: *const u16, access: u32, disposition: u32, flags: u32, compression: u32, result: *mut u32) -> *mut c_void);
windows_link::link!("wimgapi.dll" "system" fn WIMCloseHandle(handle: *mut c_void) -> i32);
windows_link::link!("wimgapi.dll" "system" fn WIMSetTemporaryPath(wim: *mut c_void, path: *const u16) -> i32);
windows_link::link!("wimgapi.dll" "system" fn WIMSetReferenceFile(wim: *mut c_void, path: *const u16, flags: u32) -> i32);
windows_link::link!("wimgapi.dll" "system" fn WIMGetImageCount(wim: *mut c_void) -> u32);
windows_link::link!("wimgapi.dll" "system" fn WIMLoadImage(wim: *mut c_void, index: u32) -> *mut c_void);
windows_link::link!("wimgapi.dll" "system" fn WIMExportImage(image: *mut c_void, wim: *mut c_void, flags: u32) -> i32);
windows_link::link!("wimgapi.dll" "system" fn WIMSetBootImage(wim: *mut c_void, index: u32) -> i32);
windows_link::link!("wimgapi.dll" "system" fn WIMRegisterMessageCallback(wim: *mut c_void, callback: *const c_void, user: *mut c_void) -> u32);
windows_link::link!("wimgapi.dll" "system" fn WIMUnregisterMessageCallback(wim: *mut c_void, callback: *const c_void) -> i32);

const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const CREATE_ALWAYS: u32 = 2;
const OPEN_EXISTING: u32 = 3;
const COMPRESS_NONE: u32 = 0;
const COMPRESS_LZX: u32 = 2;
/// Needed to open a file in the solid format the update servers use. The
/// library does not find this out by itself; DISM goes by the `.esd` name.
const FLAG_SOLID: u32 = 0x2000_0000;
const REFERENCE_APPEND: u32 = 0x0001_0000;
/// The message that reports progress: its first value is a percentage.
const MESSAGE_PROGRESS: u32 = 0x8000 + 0x1476 + 2;
const MESSAGE_ERROR: u32 = 0x8000 + 0x1476 + 9;
const MESSAGE_WARNING: u32 = 0x8000 + 0x1476 + 15;
/// What the library is answered to make it give up what it is doing.
const ANSWER_ABORT: u32 = 0xFFFF_FFFF;
/// The error it then reports.
const ERROR_REQUEST_ABORTED: i32 = 1235;
/// Keeps `expand.exe` from opening a console window.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// The edition file holds the setup files, the recovery environment and Windows, in this order.
const IMAGE_RECOVERY: u32 = 2;
const IMAGE_WINDOWS: u32 = 3;

/// How the image is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    /// Fastest to write and to apply; more than twice the size (7.5 GB against 3 GB for Windows 10).
    None,
    /// The usual choice for an `install.wim`.
    Lzx,
}

/// Which image is being written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Windows,
    Recovery,
}

/// What [`assemble`] reports while it runs.
#[derive(Debug, Clone, PartialEq)]
pub enum Step<'a> {
    /// A package is being unpacked so that its contents can be used.
    Unpacking { name: &'a str, number: usize, of: usize },
    /// An image is being written.
    Writing { part: Part, percent: u32 },
}

/// The files [`assemble`] made.
#[derive(Debug, Clone, PartialEq)]
pub struct Assembled {
    /// The image of Windows; it is image 1 of this file.
    pub image: PathBuf,
    /// The recovery environment, which Windows expects at
    /// `Windows\System32\Recovery\Winre.wim` once the image has been applied.
    pub recovery: PathBuf,
    /// Packages that were left out because they could not be unpacked into something usable.
    pub skipped: Vec<String>,
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn failed(what: &str, path: &Path) -> Error {
    Error::io(format!("cannot {what} {}", path.display()), std::io::Error::last_os_error())
}

/// A handle of the imaging library, closed when dropped.
struct Handle(*mut c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle came from the library and is closed exactly once.
        unsafe { WIMCloseHandle(self.0) };
    }
}

/// An image file that is open.
struct Wim {
    handle: Handle,
    path: PathBuf,
}

/// An image inside an open file. Borrowing the file keeps it open for as long.
struct Image<'w> {
    handle: Handle,
    wim: &'w Wim,
}

/// Whether an image file is in the solid format, told from its header.
fn is_solid(path: &Path) -> Result<bool> {
    let mut header = Vec::new();
    let read = std::fs::File::open(path).and_then(|file| file.take(16).read_to_end(&mut header));
    read.map_err(|e| Error::io(format!("cannot read {}", path.display()), e))?;
    if header.len() < 16 || &header[..8] != b"MSWIM\0\0\0" {
        return Err(Error::msg(format!("{} is not an image file", path.display())));
    }
    Ok(u32::from_le_bytes([header[12], header[13], header[14], header[15]]) == 0xE00)
}

impl Wim {
    fn open(path: &Path, temporary: &Path) -> Result<Wim> {
        let flags = if is_solid(path)? { FLAG_SOLID } else { 0 };
        Wim::with(path, GENERIC_READ, OPEN_EXISTING, flags, COMPRESS_NONE, temporary, "open")
    }

    fn create(path: &Path, compression: u32, temporary: &Path) -> Result<Wim> {
        Wim::with(path, GENERIC_READ | GENERIC_WRITE, CREATE_ALWAYS, 0, compression, temporary, "create")
    }

    fn with(path: &Path, access: u32, disposition: u32, flags: u32, compression: u32, temporary: &Path, what: &str) -> Result<Wim> {
        let (name, temporary_name) = (wide(path), wide(temporary));
        let mut result = 0u32;
        // SAFETY: the strings are NUL-terminated and outlive the calls, and `result` is a live output.
        unsafe {
            let handle = WIMCreateFile(name.as_ptr(), access, disposition, flags, compression, &mut result);
            if handle.is_null() {
                return Err(failed(what, path));
            }
            let wim = Wim { handle: Handle(handle), path: path.to_path_buf() };
            // The library unpacks descriptions of images to this folder while it works.
            if WIMSetTemporaryPath(handle, temporary_name.as_ptr()) == 0 {
                return Err(failed("use the temporary folder", temporary));
            }
            Ok(wim)
        }
    }

    fn images(&self) -> u32 {
        // SAFETY: the handle is live.
        unsafe { WIMGetImageCount(self.handle.0) }
    }

    /// Let images of this file find file contents in `other`.
    fn refer(&self, other: &Path) -> Result<()> {
        let flags = REFERENCE_APPEND | if is_solid(other)? { FLAG_SOLID } else { 0 };
        let name = wide(other);
        // SAFETY: the handle is live and the string is NUL-terminated.
        if unsafe { WIMSetReferenceFile(self.handle.0, name.as_ptr(), flags) } == 0 {
            return Err(failed("use the contents of", other));
        }
        Ok(())
    }

    fn load(&self, index: u32) -> Result<Image<'_>> {
        // SAFETY: the handle is live.
        let handle = unsafe { WIMLoadImage(self.handle.0, index) };
        if handle.is_null() {
            return Err(Error::io(format!("cannot read image {index} of {}", self.path.display()), std::io::Error::last_os_error()));
        }
        Ok(Image { handle: Handle(handle), wim: self })
    }
}

/// What the library tells while it works: progress, and what went wrong.
/// It is also how the library is told to give up.
struct Monitor<'a> {
    on_percent: &'a mut dyn FnMut(u32),
    last: u32,
    complaint: Option<String>,
    stop: &'a Stop,
}

unsafe extern "system" fn on_message(message: u32, first: usize, second: isize, user: *mut c_void) -> u32 {
    // The library must not see a panic; there is nothing here that should
    // panic, but a callback given by the caller runs in it.
    let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `user` is the monitor registered together with this
        // function, which outlives the registration. For errors and
        // warnings the first value is a NUL-terminated path, or null.
        let monitor = unsafe { &mut *user.cast::<Monitor>() };
        if monitor.stop.requested() {
            return ANSWER_ABORT;
        }
        match message {
            MESSAGE_PROGRESS => {
                let percent = (first as u32).min(100);
                if percent != monitor.last {
                    monitor.last = percent;
                    (monitor.on_percent)(percent);
                }
            }
            MESSAGE_ERROR | MESSAGE_WARNING if monitor.complaint.is_none() => {
                let path = first as *const u16;
                let name = if path.is_null() {
                    String::new()
                } else {
                    // SAFETY: see above; the string is read up to its terminator.
                    unsafe {
                        let length = (0..).take_while(|i| *path.add(*i) != 0).count();
                        String::from_utf16_lossy(std::slice::from_raw_parts(path, length))
                    }
                };
                let reason = std::io::Error::from_raw_os_error(second as i32);
                monitor.complaint = Some(if name.is_empty() { reason.to_string() } else { format!("{name}: {reason}") });
            }
            _ => {}
        }
        0
    }));
    answer.unwrap_or(0)
}

impl Image<'_> {
    /// Copy this image, with all the file contents it refers to, into
    /// `destination`. Ends with [`Error::Stopped`] soon after `stop` is requested.
    fn export_to(&self, destination: &Wim, stop: &Stop, on_percent: &mut dyn FnMut(u32)) -> Result<()> {
        let mut monitor = Monitor { on_percent, last: u32::MAX, complaint: None, stop };
        let callback = on_message as *const c_void;
        // SAFETY: the handles are live. The monitor outlives the registration,
        // which is removed before it goes out of scope.
        let (ok, error) = unsafe {
            let registered = WIMRegisterMessageCallback(destination.handle.0, callback, (&raw mut monitor).cast());
            let ok = WIMExportImage(self.handle.0, destination.handle.0, 0) != 0;
            let error = std::io::Error::last_os_error();
            if registered != u32::MAX {
                WIMUnregisterMessageCallback(destination.handle.0, callback);
            }
            (ok, error)
        };
        if ok {
            return Ok(());
        }
        if stop.requested() || error.raw_os_error() == Some(ERROR_REQUEST_ABORTED) {
            return Err(Error::Stopped);
        }
        let detail = monitor.complaint.map(|complaint| format!(" ({complaint})")).unwrap_or_default();
        Err(Error::msg(format!(
            "cannot write {} from {}: {error}{detail}. A file of the build may be missing from the folder.",
            destination.path.display(),
            self.wim.path.display()
        )))
    }
}

/// The files of `folder` with the role their names give them, in a stable order.
fn inventory(folder: &Path) -> Result<Vec<(PathBuf, Role)>> {
    let listing = std::fs::read_dir(folder).map_err(|e| Error::io(format!("cannot read {}", folder.display()), e))?;
    let mut files: Vec<(PathBuf, Role)> = listing
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .filter_map(|path| {
            let role = role(path.file_name()?.to_str()?);
            Some((path, role))
        })
        .collect();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(files)
}

fn remove_folder(folder: &Path) {
    let _ = std::fs::remove_dir_all(folder);
}

/// Turn a package into a file the imaging library can take contents from.
/// Returns false when the package holds nothing of the kind.
fn convert_package(package: &Path, reference: &Path, scratch: &Path, stop: &Stop) -> Result<bool> {
    let unpacked = scratch.join("unpacked");
    remove_folder(&unpacked);
    std::fs::create_dir_all(&unpacked).map_err(|e| Error::io(format!("cannot create {}", unpacked.display()), e))?;

    let expand = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into())).join(r"System32\expand.exe");
    let cannot_run = |e| Error::io(format!("cannot run {}", expand.display()), e);
    let mut unpacking = Command::new(&expand)
        .arg("-F:*")
        .arg(package)
        .arg(&unpacked)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(cannot_run)?;
    let status = loop {
        if let Some(status) = unpacking.try_wait().map_err(cannot_run)? {
            break status;
        }
        if stop.requested() {
            let _ = unpacking.kill();
            let _ = unpacking.wait();
            remove_folder(&unpacked);
            return Err(Error::Stopped);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    // Only packages in the servicing format hold files of the image; they
    // carry a description of themselves under this name.
    let usable = status.success() && unpacked.join("update.mum").is_file();
    let result = if usable {
        let unfinished = reference.with_extension("part");
        blobs::write(&unpacked, &unfinished)
            .and_then(|_| {
                std::fs::rename(&unfinished, reference).map_err(|e| Error::io(format!("cannot create {}", reference.display()), e))
            })
            .map(|()| true)
    } else if status.success() {
        Ok(false)
    } else {
        Err(Error::msg(format!("{} could not be unpacked; it may be damaged", package.display())))
    };
    remove_folder(&unpacked);
    result
}

/// Make an image of Windows from the files of a build in `folder`.
///
/// `work` receives the unpacked packages in usable form; they are kept, so
/// that assembling again does not have to unpack them again. The image is
/// written to `output` and the recovery environment next to it.
///
/// Requesting `stop` ends it early with [`Error::Stopped`]. The packages
/// unpacked by then are kept; an image that is half written is removed.
pub fn assemble(
    folder: &Path,
    work: &Path,
    output: &Path,
    compression: Compression,
    stop: &Stop,
    on_step: &mut dyn FnMut(&Step),
) -> Result<Assembled> {
    let files = inventory(folder)?;
    let of_role = |wanted: Role| files.iter().filter(move |(_, role)| *role == wanted).map(|(path, _)| path.as_path());
    let editions: Vec<&Path> = of_role(Role::Edition).collect();
    let edition = match editions.as_slice() {
        [edition] => *edition,
        [] => return Err(Error::msg(format!("{} holds no file that describes an edition of Windows", folder.display()))),
        several => {
            let names: Vec<String> = several.iter().filter_map(|path| Some(path.file_name()?.to_string_lossy().into_owned())).collect();
            return Err(Error::msg(format!(
                "{} holds more than one edition ({}); keep one per folder",
                folder.display(),
                names.join(", ")
            )));
        }
    };

    std::fs::create_dir_all(work).map_err(|e| Error::io(format!("cannot create {}", work.display()), e))?;
    // Unpacked packages have long file names inside; a short path keeps them within what the tools accept.
    let scratch = std::env::temp_dir().join(format!("uup{}", std::process::id()));
    remove_folder(&scratch);
    let temporary = scratch.join("temporary");
    std::fs::create_dir_all(&temporary).map_err(|e| Error::io(format!("cannot create {}", temporary.display()), e))?;

    let result = (|| {
        let packages: Vec<&Path> = of_role(Role::Package).collect();
        let mut references: Vec<PathBuf> = of_role(Role::Contents).map(Path::to_path_buf).collect();
        let mut skipped = Vec::new();
        for (index, package) in packages.iter().enumerate() {
            stop.check()?;
            let name = package.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            on_step(&Step::Unpacking { name: &name, number: index + 1, of: packages.len() });
            let reference = work.join(format!("{name}.wim"));
            let unusable = work.join(format!("{name}.skip"));
            if unusable.is_file() {
                skipped.push(name);
            } else if reference.is_file() || convert_package(package, &reference, &scratch, stop)? {
                references.push(reference);
            } else {
                // Remember, so that the next run need not unpack it to find out again.
                let _ = std::fs::write(&unusable, "");
                skipped.push(name);
            }
        }

        stop.check()?;
        let source = Wim::open(edition, &temporary)?;
        if source.images() < IMAGE_WINDOWS {
            return Err(Error::msg(format!("{} does not hold the images an edition file should", edition.display())));
        }
        for reference in &references {
            source.refer(reference)?;
        }

        let recovery = output.with_file_name("winre.wim");
        let write = |index: u32, part: Part, target: &Path, compression: u32, on_step: &mut dyn FnMut(&Step)| -> Result<()> {
            let unfinished = target.with_extension("part");
            on_step(&Step::Writing { part, percent: 0 });
            {
                let image = source.load(index)?;
                let destination = Wim::create(&unfinished, compression, &temporary)?;
                image.export_to(&destination, stop, &mut |percent| on_step(&Step::Writing { part, percent }))?;
                if part == Part::Recovery {
                    // The recovery environment is started from; mark it so.
                    // SAFETY: the handle is live.
                    unsafe { WIMSetBootImage(destination.handle.0, 1) };
                }
            }
            on_step(&Step::Writing { part, percent: 100 });
            std::fs::rename(&unfinished, target).map_err(|e| Error::io(format!("cannot create {}", target.display()), e))
        };
        if let Some(parent) = output.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| Error::io(format!("cannot create {}", parent.display()), e))?;
        }
        write(IMAGE_RECOVERY, Part::Recovery, &recovery, COMPRESS_LZX, on_step)?;
        let chosen = if compression == Compression::Lzx { COMPRESS_LZX } else { COMPRESS_NONE };
        write(IMAGE_WINDOWS, Part::Windows, output, chosen, on_step)?;
        Ok(Assembled { image: output.to_path_buf(), recovery, skipped })
    })();
    remove_folder(&scratch);
    if result.is_err() {
        let _ = std::fs::remove_file(output.with_extension("part"));
        let _ = std::fs::remove_file(output.with_file_name("winre.part"));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("uup-assemble-{name}-{}", std::process::id()));
        remove_folder(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn a_folder_without_exactly_one_edition_is_explained() {
        let folder = scratch("editions");
        let run = |folder: &Path| {
            assemble(folder, &folder.join("work"), &folder.join("out").join("install.wim"), Compression::None, &Stop::new(), &mut |_| {})
        };
        assert!(run(&folder).unwrap_err().to_string().contains("no file that describes an edition"));
        std::fs::write(folder.join("core_en-gb.esd"), "x").unwrap();
        std::fs::write(folder.join("professional_en-gb.esd"), "x").unwrap();
        let message = run(&folder).unwrap_err().to_string();
        assert!(message.contains("more than one edition (core_en-gb.esd, professional_en-gb.esd)"), "{message}");
        std::fs::remove_file(folder.join("core_en-gb.esd")).unwrap();
        assert!(run(&folder).unwrap_err().to_string().contains("is not an image file"));
        assert!(run(&folder.join("nowhere")).is_err());
        remove_folder(&folder);
    }

    /// The imaging library accepts a contents file written by this crate.
    #[test]
    fn a_contents_file_is_an_image_file_to_the_library() {
        let folder = scratch("contents");
        let temporary = folder.join("temporary");
        std::fs::create_dir_all(folder.join("tree").join("sub")).unwrap();
        std::fs::create_dir_all(&temporary).unwrap();
        std::fs::write(folder.join("tree").join("one.txt"), "the first file").unwrap();
        std::fs::write(folder.join("tree").join("sub").join("two.bin"), vec![7u8; 100_000]).unwrap();

        let contents = folder.join("contents.wim");
        blobs::write(&folder.join("tree"), &contents).unwrap();
        assert!(!is_solid(&contents).unwrap());
        let opened = Wim::open(&contents, &temporary).unwrap();
        assert_eq!(opened.images(), 1);
        // Its one image, an empty folder, can be read and written out like any other.
        let copy = folder.join("copy.wim");
        opened.load(1).unwrap().export_to(&Wim::create(&copy, COMPRESS_LZX, &temporary).unwrap(), &Stop::new(), &mut |_| {}).unwrap();
        assert_eq!(Wim::open(&copy, &temporary).unwrap().images(), 1);
        assert!(opened.load(2).is_err());
        // It can be named as a place to look for contents, which is its purpose.
        let other = folder.join("other.wim");
        blobs::write(&folder.join("tree").join("sub"), &other).unwrap();
        opened.refer(&other).unwrap();
        assert!(Wim::open(&folder.join("missing.wim"), &temporary).is_err());
        drop(opened);
        remove_folder(&folder);
    }

    /// The real thing, on the files of a real build. Give their folder in
    /// `UUP_TEST_SET` and a folder to write to in `UUP_TEST_OUT`:
    ///
    ///     cargo test -p uup --release -- --ignored --nocapture
    ///
    /// With `UUP_TEST_STOP` set to a percentage, it is asked to stop when
    /// the image of Windows is that far along, and has to end tidily.
    #[test]
    #[ignore = "needs the downloaded files of a build"]
    fn a_real_build_is_assembled() {
        let set = PathBuf::from(std::env::var_os("UUP_TEST_SET").expect("UUP_TEST_SET names the folder with the files"));
        let out = PathBuf::from(std::env::var_os("UUP_TEST_OUT").expect("UUP_TEST_OUT names a folder to write to"));
        let compression = if std::env::var_os("UUP_TEST_FAST").is_some() { Compression::None } else { Compression::Lzx };
        let stop_at: Option<u32> = std::env::var("UUP_TEST_STOP").ok().map(|percent| percent.parse().expect("a percentage"));
        let stop = Stop::new();
        let started = std::time::Instant::now();
        let mut last = String::new();
        let result = assemble(&set, &out.join("references"), &out.join("install.wim"), compression, &stop, &mut |step| {
            let line = match step {
                Step::Unpacking { name, number, of } => format!("unpacking {number}/{of}: {name}"),
                Step::Writing { part, percent } => format!("writing {part:?}: {}%", percent / 10 * 10),
            };
            if line != last {
                println!("[{:>4} s] {line}", started.elapsed().as_secs());
                last = line;
            }
            if matches!(step, Step::Writing { part: Part::Windows, percent } if stop_at.is_some_and(|at| *percent >= at)) {
                stop.request();
            }
        });
        if stop_at.is_some() {
            println!("stopped after {} s: {result:?}", started.elapsed().as_secs());
            assert!(matches!(result, Err(Error::Stopped)), "{result:?}");
            assert!(out.join("winre.wim").is_file(), "what was finished stays");
            assert!(!out.join("install.wim").exists() && !out.join("install.part").exists(), "nothing half written is left");
            return;
        }
        let assembled = result.unwrap();
        println!("done after {} s: {assembled:?}", started.elapsed().as_secs());
        let temporary = out.join("check");
        std::fs::create_dir_all(&temporary).unwrap();
        assert_eq!(Wim::open(&assembled.image, &temporary).unwrap().images(), 1);
        assert_eq!(Wim::open(&assembled.recovery, &temporary).unwrap().images(), 1);
    }
}
