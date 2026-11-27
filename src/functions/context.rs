//! What the script functions act through: the disks, the network, external
//! tools and the user interface. Tests and dry runs substitute their own.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use crate::error::{Error, Result};
use crate::net::Net;
use crate::storage::{Disk, Storage};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Describe every action without performing it. Disk changes are applied
    /// to a model so later steps see their effect.
    DryRun,
    Execute,
}

/// Where progress and messages go.
pub trait Reporter {
    /// A `'message'` statement from the script.
    fn echo(&mut self, text: &str);
    /// One action, performed or (in a dry run) planned.
    fn step(&mut self, text: &str);
    /// Something the user should look at, without stopping the script.
    fn warn(&mut self, text: &str);
    /// Progress of the current step, from 0 to 1 when known.
    fn progress(&mut self, fraction: Option<f64>);
    /// A document for the user to read, such as a changelog.
    fn document(&mut self, title: &str, text: &str);
}

pub struct ProcessOutput {
    pub code: i32,
    /// Standard output and standard error, interleaved as lines arrived.
    pub output: String,
}

/// Runs external programs.
pub trait Shell {
    /// `arguments` is the exact command line tail; it is not re-quoted.
    fn run(&mut self, program: &Path, arguments: &str, on_line: &mut dyn FnMut(&str)) -> Result<ProcessOutput>;
}

/// The Windows tools the deployment relies on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    BcdEdit,
    BcdBoot,
    Dism,
    DiskPart,
}

impl Tool {
    pub const fn file_name(self) -> &'static str {
        match self {
            Tool::BcdEdit => "bcdedit.exe",
            Tool::BcdBoot => "bcdboot.exe",
            Tool::Dism => "dism.exe",
            Tool::DiskPart => "diskpart.exe",
        }
    }

    pub fn path(self) -> PathBuf {
        let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        root.join("System32").join(self.file_name())
    }
}

pub struct Context {
    pub mode: Mode,
    /// Whether read-only network lookups may be made. Always true when executing.
    pub online: bool,
    /// Folder of the running script; relative paths in the script start here.
    pub base_dir: PathBuf,
    pub reporter: Box<dyn Reporter>,
    pub storage: Box<dyn Storage>,
    pub shell: Box<dyn Shell>,
    pub net: Box<dyn Net>,
    /// GitHub release listings already fetched, by `owner/repo`.
    pub(crate) releases: HashMap<String, serde_json::Value>,
}

impl Context {
    pub fn new(
        mode: Mode,
        online: bool,
        base_dir: PathBuf,
        reporter: Box<dyn Reporter>,
        storage: Box<dyn Storage>,
        shell: Box<dyn Shell>,
        net: Box<dyn Net>,
    ) -> Context {
        Context { mode, online: online || mode == Mode::Execute, base_dir, reporter, storage, shell, net, releases: HashMap::new() }
    }

    pub fn dry(&self) -> bool {
        self.mode == Mode::DryRun
    }

    /// Resolve a path written in a script. Relative paths are relative to the
    /// script's folder.
    ///
    /// A path that starts with a separator but names no drive is refused: it
    /// is what `"{root}\EFI"` turns into when `root` is empty, and it would
    /// silently land on whatever drive the tool was started from.
    pub fn path(&self, text: &str) -> Result<PathBuf> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err(Error::msg("a path is empty"));
        }
        let path = Path::new(trimmed);
        let mut components = path.components();
        match components.next() {
            Some(Component::RootDir) => {
                Err(Error::msg(format!("the path '{trimmed}' names no drive; the partition it was built from was probably not found")))
            }
            // `E:` alone means the root of drive E, not the current folder on it.
            Some(Component::Prefix(prefix)) if components.next().is_none() => {
                Ok(PathBuf::from(format!("{}\\", prefix.as_os_str().to_string_lossy())))
            }
            Some(Component::Prefix(_)) => Ok(path.to_path_buf()),
            _ => {
                // `absolute` also folds away `..`, so messages show the real target.
                let joined = self.base_dir.join(path);
                Ok(std::path::absolute(&joined).unwrap_or(joined))
            }
        }
    }

    /// The disk with this number, provided it may be modified.
    pub fn writable_disk(&mut self, number: u32) -> Result<Disk> {
        let disk = self.storage.disk(number)?;
        if disk.is_system {
            return Err(Error::msg(format!(
                "refusing to modify disk {number} ({}): it holds the running Windows installation",
                disk.friendly_name
            )));
        }
        Ok(disk)
    }

    /// Run one of the Windows tools. In a dry run the command line is
    /// reported instead and an empty, successful result is returned.
    pub fn tool(&mut self, tool: Tool, arguments: &str, on_line: &mut dyn FnMut(&str)) -> Result<ProcessOutput> {
        self.reporter.step(&format!("{} {arguments}", tool.file_name()));
        if self.dry() {
            return Ok(ProcessOutput { code: 0, output: String::new() });
        }
        let program = tool.path();
        if !program.is_file() {
            return Err(Error::msg(format!("{} was not found at {}", tool.file_name(), program.display())));
        }
        self.shell.run(&program, arguments, on_line)
    }
}

/// A path as a command line argument: quoted when it contains spaces. A
/// trailing backslash is doubled inside quotes so it does not escape the
/// closing quote.
pub fn quote(path: &Path) -> String {
    let text = path.display().to_string();
    if !text.contains(' ') {
        text
    } else if text.ends_with('\\') {
        format!("\"{text}\\\"")
    } else {
        format!("\"{text}\"")
    }
}

#[cfg(test)]
pub(crate) mod testing {
    //! Stand-ins for the outside world.

    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;
    use crate::net::Progress;
    use crate::storage::sim::SimStorage;

    /// Everything a script did, in order.
    pub type Log = Rc<RefCell<Vec<String>>>;

    pub struct LogReporter(pub Log);

    impl Reporter for LogReporter {
        fn echo(&mut self, text: &str) {
            self.0.borrow_mut().push(format!("echo: {text}"));
        }
        fn step(&mut self, text: &str) {
            self.0.borrow_mut().push(format!("step: {text}"));
        }
        fn warn(&mut self, text: &str) {
            self.0.borrow_mut().push(format!("warn: {text}"));
        }
        fn progress(&mut self, _: Option<f64>) {}
        fn document(&mut self, title: &str, text: &str) {
            self.0.borrow_mut().push(format!("document: {title}: {text}"));
        }
    }

    /// Answers tool invocations from a script of canned outputs.
    pub struct FakeShell {
        pub log: Log,
        /// `(substring of the arguments, exit code, output)`; first match wins.
        pub replies: Vec<(&'static str, i32, &'static str)>,
    }

    impl Shell for FakeShell {
        fn run(&mut self, program: &Path, arguments: &str, on_line: &mut dyn FnMut(&str)) -> Result<ProcessOutput> {
            let name = program.file_name().unwrap().to_string_lossy().into_owned();
            self.log.borrow_mut().push(format!("run: {name} {arguments}"));
            let (code, output) =
                self.replies.iter().find(|(needle, _, _)| arguments.contains(needle)).map_or((0, ""), |(_, code, output)| (*code, *output));
            output.lines().for_each(&mut *on_line);
            Ok(ProcessOutput { code, output: output.to_string() })
        }
    }

    /// Serves fixed bodies by URL and records what was asked for.
    pub struct FakeNet {
        pub log: Log,
        pub pages: Vec<(&'static str, Vec<u8>)>,
    }

    impl FakeNet {
        fn body(&self, url: &str) -> Result<Vec<u8>> {
            self.log.borrow_mut().push(format!("get: {url}"));
            self.pages
                .iter()
                .find(|(known, _)| *known == url)
                .map(|(_, body)| body.clone())
                .ok_or_else(|| Error::msg(format!("{url} answered HTTP 404")))
        }
    }

    impl Net for FakeNet {
        fn get(&mut self, url: &str) -> Result<Vec<u8>> {
            self.body(url)
        }
        fn download(&mut self, url: &str, destination: &Path, progress: Progress) -> Result<()> {
            let body = self.body(url)?;
            std::fs::write(destination, &body).map_err(|e| Error::io("cannot write", e))?;
            progress(body.len() as u64, Some(body.len() as u64));
            Ok(())
        }
    }

    pub struct Harness {
        pub log: Log,
        pub ctx: Context,
    }

    /// A context over simulated disks, with a fake shell and network.
    pub fn harness(
        mode: Mode,
        base_dir: &Path,
        disks: Vec<Disk>,
        replies: Vec<(&'static str, i32, &'static str)>,
        pages: Vec<(&'static str, Vec<u8>)>,
    ) -> Harness {
        let log: Log = Rc::default();
        let ctx = Context::new(
            mode,
            true,
            base_dir.to_path_buf(),
            Box::new(LogReporter(log.clone())),
            Box::new(SimStorage::new(disks, vec!['C'])),
            Box::new(FakeShell { log: log.clone(), replies }),
            Box::new(FakeNet { log: log.clone(), pages }),
        );
        Harness { log, ctx }
    }

    impl Harness {
        pub fn lines(&self) -> Vec<String> {
            self.log.borrow().clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::harness;
    use super::*;
    use crate::storage::sim::SimStorage;

    #[test]
    fn script_paths_resolve_against_the_script_folder() {
        let ctx = harness(Mode::DryRun, Path::new(r"C:\Feed\Devices\Lumia"), vec![], vec![], vec![]).ctx;
        assert_eq!(ctx.path("Packages").unwrap(), Path::new(r"C:\Feed\Devices\Lumia\Packages"));
        assert_eq!(ctx.path(r"..\..\Content\Developer Menu").unwrap(), Path::new(r"C:\Feed\Content\Developer Menu"));
        assert_eq!(ctx.path(r"E:\EFI\Boot").unwrap(), Path::new(r"E:\EFI\Boot"));
        assert_eq!(ctx.path("E:").unwrap(), Path::new(r"E:\"));
        assert_eq!(ctx.path(r"E:\").unwrap(), Path::new(r"E:\"));
    }

    #[test]
    fn a_path_built_from_a_missing_partition_is_refused() {
        let ctx = harness(Mode::DryRun, Path::new(r"C:\Feed"), vec![], vec![], vec![]).ctx;
        let message = ctx.path(r"\EFI\Microsoft\Boot\BCD").unwrap_err().to_string();
        assert!(message.contains("names no drive"), "{message}");
        assert!(ctx.path("  ").is_err());
    }

    #[test]
    fn the_system_disk_is_never_writable() {
        let mut system = SimStorage::phone_disk(0);
        system.is_system = true;
        let mut ctx = harness(Mode::DryRun, Path::new("."), vec![system, SimStorage::phone_disk(3)], vec![], vec![]).ctx;
        assert!(ctx.writable_disk(0).unwrap_err().to_string().contains("refusing to modify disk 0"));
        assert_eq!(ctx.writable_disk(3).unwrap().number, 3);
        assert!(ctx.writable_disk(7).is_err());
    }

    #[test]
    fn quoting_keeps_command_lines_intact() {
        assert_eq!(quote(Path::new(r"E:\Windows")), r"E:\Windows");
        assert_eq!(quote(Path::new(r"C:\My Images\install.wim")), r#""C:\My Images\install.wim""#);
        assert_eq!(quote(Path::new(r"C:\My Drivers\")), r#""C:\My Drivers\\""#);
    }

    #[test]
    fn tools_are_reported_but_not_run_in_a_dry_run() {
        let mut h = harness(Mode::DryRun, Path::new("."), vec![], vec![], vec![]);
        let output = h.ctx.tool(Tool::BcdEdit, "/enum", &mut |_| {}).unwrap();
        assert_eq!((output.code, output.output.as_str()), (0, ""));
        assert_eq!(h.lines(), ["step: bcdedit.exe /enum"]);
    }
}
