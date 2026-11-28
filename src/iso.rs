//! Working with one installation disc image (an `.iso` file): downloading
//! it, noticing that a browser has finished downloading it, and taking the
//! Windows image out of it.
//!
//! Windows reads such files itself. It attaches one as a read-only disc
//! drive, which is what opening one in Explorer does, and that needs no
//! administrator rights. Here the file is attached without a drive letter,
//! the image is copied out, and the file is let go of again.

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::Duration;

use uup::hash::{Digest, Sha256};
use uup::{Error, Result, Stop, Transport};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Storage::Vhd::{
    ATTACH_VIRTUAL_DISK_FLAG_NO_DRIVE_LETTER, ATTACH_VIRTUAL_DISK_FLAG_READ_ONLY, AttachVirtualDisk, GetVirtualDiskPhysicalPath,
    OPEN_VIRTUAL_DISK_FLAG_NONE, OpenVirtualDisk, VIRTUAL_DISK_ACCESS_READ, VIRTUAL_STORAGE_TYPE, VIRTUAL_STORAGE_TYPE_DEVICE_ISO,
    VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{FOLDERID_Downloads, SHGetKnownFolderPath};

/// Other programs may read a file that is opened with this, but not write to it.
const SHARE_READ: u32 = 1;
/// How often a download is tried again without having got any further.
const ATTEMPTS: u32 = 5;
const PAUSE: Duration = Duration::from_millis(if cfg!(test) { 5 } else { 3000 });
/// How often a folder is looked into while waiting for a browser.
const LOOK_EVERY: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 2000 });

fn io(context: String) -> impl FnOnce(std::io::Error) -> Error {
    move |source| Error::io(context, source)
}

/// `path` with `.extension` added after whatever extension it has.
fn with_added(path: &Path, extension: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(extension);
    PathBuf::from(name)
}

// --- downloading -------------------------------------------------------------------

/// Download `url` to `target`, which gets its name only once it is complete.
///
/// What has arrived is kept in a file beside it, so a download that was
/// stopped, or broke off, continues where it was. There is no checksum to
/// compare with: the file is complete when the server has sent as much as
/// it said it would.
pub fn download(
    transport: &mut dyn Transport,
    url: &str,
    target: &Path,
    stop: &Stop,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<()> {
    if target.is_file() {
        return Ok(());
    }
    if let Some(folder) = target.parent().filter(|folder| !folder.as_os_str().is_empty()) {
        std::fs::create_dir_all(folder).map_err(io(format!("cannot create {}", folder.display())))?;
    }
    let partial = with_added(target, ".part");
    let mut failures = 0;
    loop {
        stop.check()?;
        let before = std::fs::metadata(&partial).map_or(0, |metadata| metadata.len());
        match attempt(transport, url, &partial, stop, on_progress) {
            Ok(()) => return std::fs::rename(&partial, target).map_err(io(format!("cannot create {}", target.display()))),
            Err(error) if error.is_temporary() => {
                // An attempt that got further is not a failed one.
                let after = std::fs::metadata(&partial).map_or(0, |metadata| metadata.len());
                failures = if after > before { 1 } else { failures + 1 };
                if failures >= ATTEMPTS {
                    return Err(error);
                }
                stop.wait(PAUSE * failures)?;
            }
            Err(error) => return Err(error),
        }
    }
}

/// One attempt: continue `partial` from where it ends.
fn attempt(
    transport: &mut dyn Transport,
    url: &str,
    partial: &Path,
    stop: &Stop,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<()> {
    let failed = |source| Error::io(format!("cannot write {}", partial.display()), source);
    let mut output = OpenOptions::new().create(true).truncate(false).read(true).write(true).open(partial).map_err(failed)?;
    let have = output.metadata().map_err(failed)?.len();
    output.seek(SeekFrom::Start(have)).map_err(failed)?;
    let output = std::cell::RefCell::new(output);
    let (done, total) = (std::cell::Cell::new(have), std::cell::Cell::new(None));
    transport.get(
        url,
        have,
        &mut |head| match head.status {
            206 => {
                total.set(head.length.map(|length| have + length));
                Ok(())
            }
            // A server that does not continue sends the file from its start.
            200 => {
                let mut output = output.borrow_mut();
                output.set_len(0).map_err(failed)?;
                output.seek(SeekFrom::Start(0)).map_err(failed)?;
                done.set(0);
                total.set(head.length);
                Ok(())
            }
            // "There is nothing from there on": what is here is not the start of this file.
            416 if have > 0 => {
                output.borrow_mut().set_len(0).map_err(failed)?;
                Err(Error::Network(format!("{} would not continue the download; starting over", host_of(url))))
            }
            status => Err(Error::Status { url: url.to_string(), status }),
        },
        &mut |piece| {
            stop.check()?;
            output.borrow_mut().write_all(piece).map_err(failed)?;
            done.set(done.get() + piece.len() as u64);
            on_progress(done.get(), total.get());
            Ok(())
        },
    )?;
    output.borrow_mut().flush().map_err(failed)?;
    match total.get() {
        Some(total) if done.get() < total => Err(Error::Network(format!("the download from {} stopped early", host_of(url)))),
        _ => Ok(()),
    }
}

/// The server an address names, for messages.
fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().unwrap_or(rest)
}

// --- a file that a browser downloads --------------------------------------------------

/// The folder browsers download to, if the user has one.
pub fn downloads_dir() -> Option<PathBuf> {
    let mut path: *mut u16 = null_mut();
    // SAFETY: `path` receives a NUL-terminated string that is freed once below, whatever the outcome.
    unsafe {
        let result = SHGetKnownFolderPath(&FOLDERID_Downloads, 0, null_mut(), &mut path);
        let folder = (result >= 0 && !path.is_null()).then(|| {
            let length = (0..).take_while(|index| *path.add(*index) != 0).count();
            PathBuf::from(String::from_utf16_lossy(std::slice::from_raw_parts(path, length)))
        });
        CoTaskMemFree(path as *const c_void);
        folder
    }
}

/// Whether the file at `path` is a download that has finished. A browser
/// that is still at it either keeps the file under another name, or has a
/// companion file beside it, or holds it open for writing.
fn has_arrived(path: &Path) -> bool {
    let unfinished = [".part", ".crdownload", ".partial"].iter().any(|extension| with_added(path, extension).exists());
    std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0)
        && !unfinished
        && OpenOptions::new().read(true).share_mode(SHARE_READ).open(path).is_ok()
}

/// The file called `name` in the first of `folders` that has it complete.
pub fn find_download(name: &str, folders: &[PathBuf]) -> Option<PathBuf> {
    folders.iter().map(|folder| folder.join(name)).find(|path| has_arrived(path))
}

/// Wait until a file called `name` has arrived, complete, in one of
/// `folders`. Requesting `stop` ends the wait with [`Error::Stopped`].
pub fn await_download(name: &str, folders: &[PathBuf], stop: &Stop) -> Result<PathBuf> {
    loop {
        if let Some(found) = find_download(name, folders) {
            // Seen complete twice, a moment apart: nobody is still writing to it.
            let size = std::fs::metadata(&found).map_or(0, |metadata| metadata.len());
            stop.wait(LOOK_EVERY)?;
            if has_arrived(&found) && std::fs::metadata(&found).is_ok_and(|metadata| metadata.len() == size) {
                return Ok(found);
            }
        } else {
            stop.wait(LOOK_EVERY)?;
        }
    }
}

/// The SHA-256 checksum of a file, in lower-case hexadecimal.
pub fn checksum(path: &Path, stop: &Stop, on_progress: &mut dyn FnMut(u64, u64)) -> Result<String> {
    let failed = |source| Error::io(format!("cannot read {}", path.display()), source);
    let mut file = File::open(path).map_err(failed)?;
    let total = file.metadata().map_err(failed)?.len();
    let mut digest = Box::new(Sha256::default());
    let mut buffer = vec![0u8; 4 * 1024 * 1024];
    let mut done = 0;
    loop {
        stop.check()?;
        let read = file.read(&mut buffer).map_err(failed)?;
        if read == 0 {
            return Ok(digest.hex());
        }
        digest.update(&buffer[..read]);
        done += read as u64;
        on_progress(done, total);
    }
}

// --- reading what is on the disc -------------------------------------------------------

/// A path as a NUL-terminated string in the form Windows takes at any
/// length. In its everyday form a path may be 260 characters long at most,
/// and the name of a disc image in a folder named after it soon is longer:
/// attaching it then fails with "the system cannot find the path specified".
fn any_length(path: &Path) -> Vec<u16> {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let units: Vec<u16> = absolute.as_os_str().encode_wide().collect();
    let starts_with = |prefix: &str| units.len() >= prefix.len() && prefix.encode_utf16().eq(units[..prefix.len()].iter().copied());
    let long: Vec<u16> = if starts_with(r"\\?\") || starts_with(r"\\.\") {
        units
    } else if starts_with(r"\\") {
        // On another computer: \\server\share\... becomes \\?\UNC\server\share\...
        r"\\?\UNC\".encode_utf16().chain(units[2..].iter().copied()).collect()
    } else {
        r"\\?\".encode_utf16().chain(units).collect()
    };
    long.into_iter().chain([0]).collect()
}

/// A disc image that Windows has attached. It is let go of when this is dropped.
struct Attached {
    handle: HANDLE,
    /// The drive it appears as, such as `\\.\CDROM1`.
    device: String,
}

impl Attached {
    fn open(iso: &Path) -> Result<Attached> {
        let cannot = |what: &str, code: u32| {
            Error::io(format!("cannot {what} the disc image {}", iso.display()), std::io::Error::from_raw_os_error(code as i32))
        };
        let name = any_length(iso);
        let kind = VIRTUAL_STORAGE_TYPE { DeviceId: VIRTUAL_STORAGE_TYPE_DEVICE_ISO, VendorId: VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT };
        let mut handle: HANDLE = null_mut();
        // SAFETY: the strings and structures outlive the calls; the handle is
        // closed exactly once, by `Drop`, which also detaches the disc.
        unsafe {
            let code = OpenVirtualDisk(&kind, name.as_ptr(), VIRTUAL_DISK_ACCESS_READ, OPEN_VIRTUAL_DISK_FLAG_NONE, null(), &mut handle);
            if code != 0 {
                return Err(cannot("open", code));
            }
            let mut attached = Attached { handle, device: String::new() };
            let flags = ATTACH_VIRTUAL_DISK_FLAG_READ_ONLY | ATTACH_VIRTUAL_DISK_FLAG_NO_DRIVE_LETTER;
            let code = AttachVirtualDisk(handle, null_mut(), flags, 0, null(), null());
            // If it is attached already (the user opened it in Explorer), it can be read all the same.
            let mut buffer = [0u16; 260];
            let mut size = size_of_val(&buffer) as u32;
            if GetVirtualDiskPhysicalPath(handle, &mut size, buffer.as_mut_ptr()) != 0 {
                return Err(cannot("attach", if code != 0 { code } else { 21 }));
            }
            let length = buffer.iter().position(|unit| *unit == 0).unwrap_or(buffer.len());
            attached.device = String::from_utf16_lossy(&buffer[..length]);
            Ok(attached)
        }
    }

    /// A file on the disc, by its path there.
    fn path(&self, inside: &str) -> PathBuf {
        PathBuf::from(format!(r"{}\{inside}", self.device))
    }
}

impl Drop for Attached {
    fn drop(&mut self) {
        // SAFETY: the handle came from OpenVirtualDisk and is closed once.
        // Closing it detaches the disc, which was attached for as long as the handle lives.
        unsafe { CloseHandle(self.handle) };
    }
}

/// Copy the Windows image out of the disc image `iso` into `folder`, as
/// `install.wim` (or `install.esd`, if that is what the disc holds), and
/// return where it is. The file gets its name only once it is complete.
pub fn take_image(iso: &Path, folder: &Path, stop: &Stop, on_progress: &mut dyn FnMut(u64, u64)) -> Result<PathBuf> {
    let disc = Attached::open(iso)?;
    // Windows needs a moment to recognise what is on a disc it has just been given.
    let mut found = None;
    for _ in 0..25 {
        found = ["install.wim", "install.esd"].into_iter().find(|name| disc.path(&format!(r"sources\{name}")).is_file());
        if found.is_some() || disc.path("sources").is_dir() {
            break;
        }
        stop.wait(Duration::from_millis(200))?;
    }
    let Some(name) = found else {
        let what = if disc.path(r"sources\install.swm").is_file() {
            "holds its Windows image split into several files, which this tool cannot use"
        } else {
            r"holds no Windows image (sources\install.wim)"
        };
        return Err(Error::msg(format!("{} {what}", iso.display())));
    };

    let source = disc.path(&format!(r"sources\{name}"));
    let target = folder.join(name);
    let unfinished = with_added(&target, ".part");
    std::fs::create_dir_all(folder).map_err(io(format!("cannot create {}", folder.display())))?;
    let result = (|| {
        let read_failed = |source_error| Error::io(format!("cannot read {name} from {}", iso.display()), source_error);
        let write_failed = |source_error| Error::io(format!("cannot write {}", unfinished.display()), source_error);
        let mut input = File::open(&source).map_err(read_failed)?;
        let total = input.metadata().map_err(read_failed)?.len();
        let mut output = File::create(&unfinished).map_err(write_failed)?;
        let mut buffer = vec![0u8; 4 * 1024 * 1024];
        let mut done = 0;
        loop {
            stop.check()?;
            let read = input.read(&mut buffer).map_err(read_failed)?;
            if read == 0 {
                break;
            }
            output.write_all(&buffer[..read]).map_err(write_failed)?;
            done += read as u64;
            on_progress(done, total);
        }
        output.flush().map_err(write_failed)?;
        drop(output);
        std::fs::rename(&unfinished, &target).map_err(io(format!("cannot create {}", target.display())))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&unfinished);
    }
    result.map(|()| target)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;

    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("woa-deployer-iso-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// A small disc image in the ISO 9660 format with one folder, `SOURCES`,
    /// holding one file called `name` with `content`.
    pub(crate) fn disc_image(name: &str, content: &[u8]) -> Vec<u8> {
        const SECTOR: usize = 2048;
        let both16 = |n: u16| [n.to_le_bytes(), n.to_be_bytes()].concat();
        let both32 = |n: u32| [n.to_le_bytes(), n.to_be_bytes()].concat();
        let record = |name: &[u8], sector: u32, length: u32, folder: bool| {
            let mut body = vec![0u8];
            body.extend(both32(sector));
            body.extend(both32(length));
            body.extend([126, 11, 28, 12, 0, 0, 0, if folder { 2 } else { 0 }, 0, 0]);
            body.extend(both16(1));
            body.push(name.len() as u8);
            body.extend(name);
            if body.len() % 2 == 0 {
                body.push(0);
            }
            let mut record = vec![body.len() as u8 + 1];
            record.extend(body);
            record
        };
        let path_entry = |name: &[u8], sector: u32, big: bool| {
            let mut entry = vec![name.len() as u8, 0];
            entry.extend(if big { sector.to_be_bytes() } else { sector.to_le_bytes() });
            entry.extend(if big { 1u16.to_be_bytes() } else { 1u16.to_le_bytes() });
            entry.extend(name);
            if name.len() % 2 == 1 {
                entry.push(0);
            }
            entry
        };
        let sector = |mut data: Vec<u8>| {
            assert!(data.len() <= SECTOR);
            data.resize(SECTOR, 0);
            data
        };
        let text = |value: &str, width: usize| format!("{value:<width$}").into_bytes();
        let (root_at, sources_at, file_at) = (20u32, 21u32, 22u32);
        let file_sectors = content.len().div_ceil(SECTOR);
        let file_name = format!("{};1", name.to_ascii_uppercase());

        let root =
            [record(&[0], root_at, 2048, true), record(&[1], root_at, 2048, true), record(b"SOURCES", sources_at, 2048, true)].concat();
        let sources = [
            record(&[0], sources_at, 2048, true),
            record(&[1], root_at, 2048, true),
            record(file_name.as_bytes(), file_at, content.len() as u32, false),
        ]
        .concat();
        let little = [path_entry(&[0], root_at, false), path_entry(b"SOURCES", sources_at, false)].concat();
        let big = [path_entry(&[0], root_at, true), path_entry(b"SOURCES", sources_at, true)].concat();

        let stamp = b"2026112812000000\0".to_vec();
        let never = [b"0000000000000000".to_vec(), vec![0]].concat();
        let descriptor = [
            b"\x01CD001\x01\0".to_vec(),
            text("", 32),
            text("TEST_IMAGE", 32),
            vec![0; 8],
            both32(file_at + file_sectors as u32),
            vec![0; 32],
            both16(1),
            both16(1),
            both16(SECTOR as u16),
            both32(little.len() as u32),
            18u32.to_le_bytes().to_vec(),
            0u32.to_le_bytes().to_vec(),
            19u32.to_be_bytes().to_vec(),
            0u32.to_be_bytes().to_vec(),
            record(&[0], root_at, 2048, true),
            text("", 128 * 4 + 37 * 3),
            stamp.clone(),
            stamp,
            never.clone(),
            never,
            vec![1, 0],
        ]
        .concat();
        let mut image = vec![0u8; 16 * SECTOR];
        for part in [descriptor, b"\xffCD001\x01".to_vec(), little, big, root, sources] {
            image.extend(sector(part));
        }
        image.extend(content);
        image.resize((file_at as usize + file_sectors) * SECTOR, 0);
        image
    }

    fn content(length: usize) -> Vec<u8> {
        (0..length).map(|index| (index * 31 + 7) as u8).collect()
    }

    #[test]
    fn the_windows_image_is_taken_out_of_a_disc_image() {
        let folder = scratch("take");
        let payload = content(300_000);
        let iso = folder.join("windows.iso");
        std::fs::write(&iso, disc_image("install.wim", &payload)).unwrap();

        let mut last = (0, 0);
        let image = take_image(&iso, &folder.join("out"), &Stop::new(), &mut |done, total| last = (done, total)).unwrap();
        assert_eq!(image, folder.join("out").join("install.wim"));
        assert_eq!(std::fs::read(&image).unwrap(), payload);
        assert_eq!(last, (300_000, 300_000));
        assert!(!folder.join("out").join("install.wim.part").exists());
        // The disc image has been let go of: it can be replaced.
        std::fs::write(&iso, disc_image("install.esd", &payload[..5000])).unwrap();
        let image = take_image(&iso, &folder.join("other"), &Stop::new(), &mut |_, _| {}).unwrap();
        assert_eq!((image.file_name().unwrap().to_str().unwrap(), std::fs::read(&image).unwrap().len()), ("install.esd", 5000));

        // Asked to stop: nothing half copied is left.
        let stop = Stop::new();
        stop.request();
        assert!(matches!(take_image(&iso, &folder.join("stopped"), &stop, &mut |_, _| {}), Err(Error::Stopped)));
        assert!(!folder.join("stopped").join("install.esd").exists() && !folder.join("stopped").join("install.esd.part").exists());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_disc_without_a_usable_image_is_explained() {
        let folder = scratch("none");
        let iso = folder.join("other.iso");
        std::fs::write(&iso, disc_image("setup.exe", b"not what is wanted")).unwrap();
        let message = take_image(&iso, &folder, &Stop::new(), &mut |_, _| {}).unwrap_err().to_string();
        assert!(message.contains(r"holds no Windows image (sources\install.wim)"), "{message}");
        std::fs::write(&iso, disc_image("install.swm", b"the first part")).unwrap();
        let message = take_image(&iso, &folder, &Stop::new(), &mut |_, _| {}).unwrap_err().to_string();
        assert!(message.contains("split into several files"), "{message}");
        std::fs::write(&iso, b"this is no disc image at all").unwrap();
        let message = take_image(&iso, &folder, &Stop::new(), &mut |_, _| {}).unwrap_err().to_string();
        assert!(message.contains("the disc image") && message.contains("other.iso"), "{message}");
        assert!(take_image(&folder.join("missing.iso"), &folder, &Stop::new(), &mut |_, _| {}).is_err());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn paths_are_given_to_windows_in_the_form_that_has_no_length_limit() {
        let said = |path: &str| String::from_utf16(&any_length(Path::new(path))).unwrap();
        assert_eq!(said(r"C:\Images\windows.iso"), "\\\\?\\C:\\Images\\windows.iso\0");
        assert_eq!(
            said(r"C:\Images\sub\..\windows.iso"),
            "\\\\?\\C:\\Images\\windows.iso\0",
            "this form is taken as it is, so it is tidied first"
        );
        assert_eq!(said(r"\\server\share\windows.iso"), "\\\\?\\UNC\\server\\share\\windows.iso\0");
        assert_eq!(said(r"\\?\C:\Images\windows.iso"), "\\\\?\\C:\\Images\\windows.iso\0");

        // A disc image far down a long path can be read like any other.
        let folder = scratch("long").join("a".repeat(120)).join("b".repeat(120));
        std::fs::create_dir_all(&folder).unwrap();
        let iso = folder.join("windows.iso");
        assert!(iso.as_os_str().len() > 270);
        std::fs::write(&iso, disc_image("install.wim", b"the image")).unwrap();
        let image = take_image(&iso, &folder.join("out"), &Stop::new(), &mut |_, _| {}).unwrap();
        assert_eq!(std::fs::read(image).unwrap(), b"the image");
        std::fs::remove_dir_all(scratch("long")).unwrap();
    }

    /// A server with one file, which honours requests to continue and can be
    /// made to break off after some bytes.
    #[derive(Default)]
    pub(crate) struct Server {
        pub files: HashMap<String, Vec<u8>>,
        pub requests: Vec<(String, u64)>,
        /// Break the connection after this many bytes of the next answers, one entry each.
        pub breaks: Vec<usize>,
        pub ignores_ranges: bool,
    }

    impl Transport for Server {
        fn get(
            &mut self,
            url: &str,
            from: u64,
            head: &mut dyn FnMut(&uup::Head) -> Result<()>,
            data: &mut dyn FnMut(&[u8]) -> Result<()>,
        ) -> Result<()> {
            self.requests.push((url.to_string(), from));
            let Some(file) = self.files.get(url) else {
                return head(&uup::Head { status: 404, length: Some(0) });
            };
            let from = from as usize;
            let (status, body) = match from {
                0 => (200, &file[..]),
                _ if self.ignores_ranges => (200, &file[..]),
                _ if from >= file.len() => (416, &file[..0]),
                _ => (206, &file[from..]),
            };
            head(&uup::Head { status, length: Some(body.len() as u64) })?;
            let limit = if self.breaks.is_empty() { usize::MAX } else { self.breaks.remove(0) };
            for (index, piece) in body.chunks(1000).enumerate() {
                if (index + 1) * 1000 > limit {
                    return Err(Error::Network("the connection was closed unexpectedly".into()));
                }
                data(piece)?;
            }
            Ok(())
        }
    }

    const URL: &str = "https://download.example/windows.iso";

    /// A server that sends a disc image followed by as much padding as it
    /// takes to make a large file of it; or, given one, a real disc image.
    struct Large {
        start: Vec<u8>,
        size: u64,
        real: Option<File>,
    }

    impl Transport for Large {
        fn get(
            &mut self,
            _url: &str,
            from: u64,
            head: &mut dyn FnMut(&uup::Head) -> Result<()>,
            data: &mut dyn FnMut(&[u8]) -> Result<()>,
        ) -> Result<()> {
            head(&uup::Head { status: if from == 0 { 200 } else { 206 }, length: Some(self.size - from) })?;
            if let Some(real) = &mut self.real {
                real.seek(SeekFrom::Start(from)).unwrap();
                let mut buffer = vec![0u8; 256 * 1024];
                loop {
                    let read = real.read(&mut buffer).unwrap();
                    if read == 0 {
                        return Ok(());
                    }
                    data(&buffer[..read])?;
                }
            }
            let padding = vec![0u8; 256 * 1024];
            let mut at = from;
            while at < self.size {
                let piece = if (at as usize) < self.start.len() {
                    &self.start[at as usize..]
                } else {
                    &padding[..padding.len().min((self.size - at) as usize)]
                };
                data(piece)?;
                at += piece.len() as u64;
            }
            Ok(())
        }
    }

    /// A disc image is used the moment its download has finished. This
    /// tries that with a large file, which is where it differs from a small
    /// one: by default 3 GB of padding around a small disc image
    /// (`ISO_TEST_GIGABYTES` for another size), or the real disc image named
    /// in `ISO_TEST_FILE`. `ISO_TEST_FOLDER` names where to write, for
    /// trying a path of a particular length.
    ///
    ///     cargo test --release --lib iso::tests::a_large -- --ignored --nocapture
    #[test]
    #[ignore = "writes a file of several gigabytes"]
    fn a_large_disc_image_can_be_used_as_soon_as_it_is_downloaded() {
        let gigabytes: u64 = std::env::var("ISO_TEST_GIGABYTES").ok().and_then(|text| text.parse().ok()).unwrap_or(3);
        let named = std::env::var_os("ISO_TEST_FOLDER").filter(|folder| !folder.is_empty());
        let folder = named.map(PathBuf::from).unwrap_or_else(|| scratch("large"));
        let payload = content(200_000);
        let real = std::env::var_os("ISO_TEST_FILE").map(|path| File::open(path).unwrap());
        let size = real.as_ref().map_or(gigabytes << 30, |file| file.metadata().unwrap().len());
        let genuine = real.is_some();
        let mut server = Large { start: disc_image("install.wim", &payload), size, real };
        let target = folder.join("large disc image.iso");
        let started = std::time::Instant::now();
        download(&mut server, URL, &target, &Stop::new(), &mut |_, _| {}).unwrap();
        println!("written after {:.1} s to a path of {} characters", started.elapsed().as_secs_f32(), target.as_os_str().len());
        let image = take_image(&target, &folder.join("out"), &Stop::new(), &mut |_, _| {});
        println!(
            "taken after {:.1} s: {:?}",
            started.elapsed().as_secs_f32(),
            image.as_ref().map(|_| "the image").map_err(|error| error.to_string())
        );
        let image = image.unwrap();
        if !genuine {
            assert_eq!(std::fs::read(image).unwrap(), payload);
        }
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_download_is_continued_where_it_broke_off_or_was_stopped() {
        let folder = scratch("download");
        let file = content(50_000);
        let mut server = Server::default();
        server.files.insert(URL.to_string(), file.clone());
        let target = folder.join("kept").join("windows.iso");

        // Broken off twice on the way: continued each time, never begun again.
        server.breaks = vec![12_000, 20_000];
        let mut seen = Vec::new();
        download(&mut server, URL, &target, &Stop::new(), &mut |done, total| seen.push((done, total))).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), file);
        assert_eq!(server.requests.iter().map(|(_, from)| *from).collect::<Vec<_>>(), [0, 12_000, 32_000]);
        assert!(seen.windows(2).all(|pair| pair[0].0 < pair[1].0) && seen.last() == Some(&(50_000, Some(50_000))), "{:?}", seen.last());
        assert!(!with_added(&target, ".part").exists());
        // Complete: nobody is asked again.
        server.requests.clear();
        download(&mut server, URL, &target, &Stop::new(), &mut |_, _| {}).unwrap();
        assert!(server.requests.is_empty());

        // Stopped half way, then taken up again.
        std::fs::remove_file(&target).unwrap();
        let stop = Stop::new();
        let result = download(&mut server, URL, &target, &stop, &mut |done, _| {
            if done >= 20_000 {
                stop.request();
            }
        });
        assert!(matches!(result, Err(Error::Stopped)));
        let kept = std::fs::metadata(with_added(&target, ".part")).unwrap().len();
        assert!((20_000..30_000).contains(&kept) && !target.exists(), "{kept}");
        server.requests.clear();
        download(&mut server, URL, &target, &Stop::new(), &mut |_, _| {}).unwrap();
        assert_eq!((server.requests.as_slice(), std::fs::read(&target).unwrap()), (&[(URL.to_string(), kept)][..], file.clone()));

        // A server that does not continue sends everything; that works too.
        std::fs::remove_file(&target).unwrap();
        std::fs::write(with_added(&target, ".part"), &file[..7000]).unwrap();
        server.ignores_ranges = true;
        download(&mut server, URL, &target, &Stop::new(), &mut |_, _| {}).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), file);

        // A file that is not there is not tried again and again.
        server.requests.clear();
        let missing = download(&mut server, "https://download.example/gone.iso", &folder.join("gone.iso"), &Stop::new(), &mut |_, _| {});
        assert!(matches!(missing, Err(Error::Status { status: 404, .. })) && server.requests.len() == 1);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_file_a_browser_is_still_downloading_is_not_taken() {
        let folder = scratch("browser");
        let (downloads, other) = (folder.join("Downloads"), folder.join("Other"));
        std::fs::create_dir_all(&downloads).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let folders = [downloads.clone(), other.clone()];
        let name = "windows.iso";
        assert_eq!(find_download(name, &folders), None);

        // The way one browser does it: an empty file under the final name and the content beside it.
        std::fs::write(downloads.join(name), b"").unwrap();
        std::fs::write(downloads.join("windows.iso.part"), b"half of it").unwrap();
        assert_eq!(find_download(name, &folders), None);
        std::fs::write(downloads.join(name), b"all of it").unwrap();
        assert_eq!(find_download(name, &folders), None, "its companion file is still there");
        // Another keeps it open for writing until it is done.
        std::fs::write(other.join(name), b"some").unwrap();
        let writing = OpenOptions::new().append(true).open(other.join(name)).unwrap();
        assert_eq!(find_download(name, &folders), None);
        drop(writing);
        assert_eq!(find_download(name, &folders), Some(other.join(name)));
        std::fs::remove_file(downloads.join("windows.iso.part")).unwrap();
        assert_eq!(find_download(name, &folders), Some(downloads.join(name)), "the first folder that has it");

        // Waiting ends when it is there, or when asked to.
        assert_eq!(await_download(name, &folders, &Stop::new()).unwrap(), downloads.join(name));
        let stop = Stop::new();
        stop.request();
        assert!(matches!(await_download("never.iso", &folders, &stop), Err(Error::Stopped)));

        // The checksum is the one everybody else would work out for the same content.
        std::fs::write(folder.join("abc.iso"), b"abc").unwrap();
        let mut seen = (0, 0);
        let sum = checksum(&folder.join("abc.iso"), &Stop::new(), &mut |done, total| seen = (done, total)).unwrap();
        assert_eq!(sum, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(seen, (3, 3));
        std::fs::remove_dir_all(folder).unwrap();
    }
}
