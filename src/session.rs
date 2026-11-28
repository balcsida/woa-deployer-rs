//! Loading, preparing and running one script.
//!
//! This is the part the command line and the window share, so that both
//! apply the same checks before a disk is changed.

use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::functions::{Builtins, Context, DISK_CHANGING, ELEVATED, Mode, Reporter, Runner};
use crate::net::{Net, Progress, WinHttp};
use crate::platform::{SystemShell, is_elevated};
use crate::script::ast::Script;
use crate::script::check::{self, Diagnostic};
use crate::script::interp::{self, Variables};
use crate::script::requirements::{self, Kind, Requirement};
use crate::script::{Source, parser};
use crate::storage::sim::SimStorage;
use crate::storage::windows::{WinStorage, drive_letters, list_disks};
use crate::storage::{Disk, Storage};

/// A script that has been read and parsed.
pub struct Loaded {
    pub source: Source,
    pub script: Script,
    pub requirements: Vec<Requirement>,
}

impl Loaded {
    /// Read and parse a script. Errors say where in which file they are.
    pub fn open(path: &Path) -> Result<Loaded> {
        let source = Source::load(path)?;
        let script = parser::parse(&source.text).map_err(|e| Error::msg(source.describe(&e)))?;
        let requirements = requirements::parse(&source.text).map_err(|e| Error::msg(source.describe(&e)))?;
        Ok(Loaded { source, script, requirements })
    }

    /// What the static checker has to say. `given` names variables supplied
    /// from outside the script besides its requirements.
    pub fn diagnostics(&self, given: &[String]) -> Vec<Diagnostic> {
        check::check(&self.script, &self.requirements, given, &Builtins)
    }

    /// The folder relative paths in the script start from: the script's own.
    pub fn base_dir(&self) -> PathBuf {
        let path = self.source.path();
        let folder = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
        std::path::absolute(folder).unwrap_or_else(|_| folder.to_path_buf())
    }

    /// The disk-changing functions the script calls.
    pub fn disk_changing_calls(&self) -> Vec<&str> {
        self.script.called_names().into_iter().filter(|name| DISK_CHANGING.contains(name)).collect()
    }

    /// Whether running the script for real takes administrator rights.
    pub fn needs_elevation(&self) -> bool {
        self.script.called_names().into_iter().any(|name| DISK_CHANGING.contains(&name) || ELEVATED.contains(&name))
    }
}

/// How a script is to be run.
pub struct Request<'a> {
    /// `name=value` pairs: the script's requirements and any extra variables.
    pub settings: &'a [(String, String)],
    /// Really do it, rather than show what would happen.
    pub execute: bool,
    /// Dry runs only: whether read-only network lookups may be made.
    pub online: bool,
    /// Dry runs only: a made-up disk to run against (see [`SimStorage::profile`]).
    pub simulate: Option<&'a str>,
}

/// A script that has passed every check and is ready to run.
pub struct Prepared {
    pub execute: bool,
    pub variables: Variables,
    /// Things worth telling the user, such as defaults that were filled in.
    pub notes: Vec<String>,
    /// The disk the script was given, as it is now.
    pub target: Option<Disk>,
    online: bool,
    storage: Box<dyn Storage>,
}

/// Says nothing: used while rehearsing.
struct Quiet;

impl Reporter for Quiet {
    fn echo(&mut self, _: &str) {}
    fn step(&mut self, _: &str) {}
    fn warn(&mut self, _: &str) {}
    fn progress(&mut self, _: Option<f64>) {}
    fn document(&mut self, _: &str, _: &str) {}
}

/// A network that must not be reached: rehearsals are offline.
struct NoNetwork;

impl Net for NoNetwork {
    fn get(&mut self, url: &str) -> Result<Vec<u8>> {
        Err(Error::msg(format!("{url} was requested during an offline rehearsal")))
    }

    fn download(&mut self, url: &str, _: &Path, _: Progress) -> Result<()> {
        Err(Error::msg(format!("{url} was requested during an offline rehearsal")))
    }
}

/// Run the script against a copy of the current disk layout, offline and
/// without starting any tool, so that a script which is bound to fail (no
/// such partition, not enough space, the wrong disk) fails before anything
/// real has been done.
fn rehearse(loaded: &Loaded, variables: &Variables) -> Result<()> {
    let mut ctx = Context::new(
        Mode::DryRun,
        false,
        loaded.base_dir(),
        Box::new(Quiet),
        Box::new(SimStorage::new(list_disks(), drive_letters())),
        Box::new(SystemShell),
        Box::new(NoNetwork),
    );
    interp::run(&loaded.script, variables.clone(), &mut Runner { ctx: &mut ctx }).map(|_| ())
}

/// Check everything that can be checked before the script starts, and choose
/// what it will run against. When executing, that includes a rehearsal.
///
/// Nothing has been changed when this returns, whether it succeeds or not.
pub fn prepare(loaded: &Loaded, request: &Request) -> Result<Prepared> {
    let execute = request.execute;
    if execute && request.simulate.is_some() {
        return Err(Error::msg("a made-up disk can only be used in a dry run"));
    }

    let (variables, notes) = requirements::resolve(&loaded.requirements, request.settings)?;
    let target_disk = loaded
        .requirements
        .iter()
        .find(|requirement| requirement.kind == Kind::Disk)
        .and_then(|requirement| variables.get(&requirement.key))
        .and_then(|value| value.to_int().ok())
        .and_then(|number| u32::try_from(number).ok());

    let mut storage: Box<dyn Storage> = if execute {
        // Only the disk the script was given can be changed.
        Box::new(target_disk.map_or_else(WinStorage::read_only, WinStorage::for_disk))
    } else {
        let disks = match request.simulate {
            Some(profile) => vec![SimStorage::profile(profile, target_disk.unwrap_or(0))?],
            None => list_disks(),
        };
        if let Some(number) = target_disk.filter(|number| !disks.iter().any(|disk| disk.number == *number)) {
            return Err(Error::msg(format!(
                "there is no disk {number}; list the disks with 'woa-deployer disks', \
                 or try the script on a made-up disk with --simulate phone or --simulate blank"
            )));
        }
        Box::new(SimStorage::new(disks, drive_letters()))
    };

    if execute {
        if !storage.can_modify() {
            let blocked = loaded.disk_changing_calls();
            if !blocked.is_empty() {
                return Err(Error::msg(format!(
                    "the script changes a disk ({}) but declares no '// Requires Disk', so there is no disk it may change.\n\
                     Nothing was done.",
                    blocked.join(", ")
                )));
            }
        }
        if loaded.needs_elevation() && !is_elevated() {
            return Err(Error::msg("this script needs administrator rights to run for real; start it from an elevated prompt"));
        }
        // A missing image would otherwise only be noticed after the disk has been repartitioned.
        for requirement in loaded.requirements.iter().filter(|requirement| requirement.kind == Kind::WimFile) {
            let path = variables.get(&format!("{}Path", requirement.key)).map(ToString::to_string).unwrap_or_default();
            if !Path::new(&path).is_file() {
                return Err(Error::msg(format!("the image {path} does not exist. Nothing was done.")));
            }
        }
        rehearse(loaded, &variables).map_err(|error| {
            Error::msg(format!(
                "{}\nThe script would fail at this point, so it was not started. Nothing was done.",
                loaded.source.describe(&error)
            ))
        })?;
    }

    let target = target_disk.map(|number| storage.disk(number)).transpose()?;
    Ok(Prepared { execute, variables, notes, target, online: request.online, storage })
}

/// Run a prepared script, reporting to `reporter`. An error says where in
/// the script it happened.
pub fn run(loaded: &Loaded, mut prepared: Prepared, reporter: Box<dyn Reporter>) -> Result<()> {
    // The user may have taken a while to confirm. If the disk was swapped or
    // repartitioned in the meantime, what was checked and shown no longer holds.
    if let (true, Some(checked)) = (prepared.execute, &prepared.target) {
        let unchanged = prepared.storage.disk(checked.number).is_ok_and(|now| same_disk(checked, &now));
        if !unchanged {
            return Err(Error::msg(format!(
                "disk {} is no longer the disk that was checked ({}, {}), or its partitions have changed since. Nothing was done.",
                checked.number, checked.friendly_name, checked.size
            )));
        }
    }
    let mut ctx = Context::new(
        if prepared.execute { Mode::Execute } else { Mode::DryRun },
        prepared.online,
        loaded.base_dir(),
        reporter,
        prepared.storage,
        Box::new(SystemShell),
        Box::new(WinHttp::new()?),
    );
    let result = interp::run(&loaded.script, prepared.variables, &mut Runner { ctx: &mut ctx });
    ctx.reporter.progress(None);
    result.map(|_| ()).map_err(|error| Error::msg(loaded.source.describe(&error)))
}

/// Whether `now` is still the disk that was looked at as `then`: the same
/// device with the same partitions in the same places.
fn same_disk(then: &Disk, now: &Disk) -> bool {
    let layout = |disk: &Disk| disk.partitions.iter().map(|p| (p.number, p.offset, p.size)).collect::<Vec<_>>();
    (then.number, &then.friendly_name, then.size, then.sector_size) == (now.number, &now.friendly_name, now.size, now.sector_size)
        && layout(then) == layout(now)
}

/// A disk in one line, for showing which one is meant.
pub fn describe_disk(disk: &Disk) -> String {
    let mut tags = vec![disk.style.name().to_string()];
    if disk.removable {
        tags.push("removable".into());
    }
    if disk.is_system {
        tags.push("holds the running Windows".into());
    }
    format!("disk {} ({}, {}, {})", disk.number, disk.friendly_name, disk.size, tags.join(", "))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;
    use crate::script::check::Severity;

    fn script(name: &str, text: &str) -> (PathBuf, Loaded) {
        let dir = std::env::temp_dir().join(format!("woa-deployer-session-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Main.txt");
        std::fs::write(&path, text).unwrap();
        let loaded = Loaded::open(&path).unwrap();
        (dir, loaded)
    }

    fn settings(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    struct Lines(Rc<RefCell<Vec<String>>>);

    impl Reporter for Lines {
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
        fn document(&mut self, title: &str, _: &str) {
            self.0.borrow_mut().push(format!("document: {title}"));
        }
    }

    const PHONE: &str = "// Requires Disk \"Disk\" As \"The phone\"\n\
        Main\n{\n\t'Looking'\n\troot = GetPartitionRoot(\"Disk={Disk}, Name='EFIESP'\");\n\tRemovePartition(\"Disk={Disk}, Name='Data'\");\n}\n";

    #[test]
    fn a_dry_run_on_a_made_up_disk_reports_its_steps() {
        let (dir, loaded) = script("dry", PHONE);
        assert!(loaded.diagnostics(&[]).iter().all(|d| d.severity != Severity::Error));
        assert!(loaded.needs_elevation());
        assert_eq!(loaded.disk_changing_calls(), ["RemovePartition"]);
        assert_eq!(loaded.base_dir(), dir);

        let given = settings(&[("Disk", "7")]);
        let prepared = prepare(&loaded, &Request { settings: &given, execute: false, online: false, simulate: Some("phone") }).unwrap();
        let target = prepared.target.clone().unwrap();
        assert_eq!((target.number, target.partitions.len()), (7, 4));
        assert!(describe_disk(&target).starts_with("disk 7 (Simulated phone"), "{}", describe_disk(&target));

        let lines = Rc::new(RefCell::new(Vec::new()));
        run(&loaded, prepared, Box::new(Lines(lines.clone()))).unwrap();
        let lines = lines.borrow();
        assert_eq!(lines[0], "echo: Looking");
        assert!(lines[1].starts_with("step: mount partition 2 'EFIESP' of disk 7"), "{lines:?}");
        assert!(lines[2].starts_with("step: remove partition 4 'Data' of disk 7"), "{lines:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failing_script_says_where_it_failed() {
        let (dir, loaded) = script("fail", "Main\n{\n\tFail(\"no luck\");\n}\n");
        let prepared = prepare(&loaded, &Request { settings: &[], execute: false, online: false, simulate: None }).unwrap();
        assert!(prepared.target.is_none());
        let message = run(&loaded, prepared, Box::new(Quiet)).unwrap_err().to_string();
        assert!(message.contains("Main.txt:3:") && message.contains("no luck"), "{message}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mistakes_are_caught_before_anything_runs() {
        let (dir, loaded) = script("mistakes", PHONE);
        let request = |settings, execute, simulate| Request { settings, execute, online: false, simulate };

        let message = prepare(&loaded, &request(&[], false, Some("phone"))).err().unwrap().to_string();
        assert!(message.contains("needs values it was not given"), "{message}");

        // Disk 99 does not exist on any machine this test runs on.
        let given = settings(&[("Disk", "99")]);
        let message = prepare(&loaded, &request(&given, false, None)).err().unwrap().to_string();
        assert!(message.contains("there is no disk 99"), "{message}");

        let message = prepare(&loaded, &request(&given, true, Some("phone"))).err().unwrap().to_string();
        assert!(message.contains("only be used in a dry run"), "{message}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_swapped_or_repartitioned_disk_is_noticed() {
        let phone = SimStorage::phone_disk(3);
        let mut remounted = phone.clone();
        remounted.partitions[1].volume.as_mut().unwrap().letter = Some('Q');
        assert!(same_disk(&phone, &remounted), "a drive letter coming or going is not a different disk");

        let mut renamed = phone.clone();
        renamed.friendly_name = "Another phone".into();
        let mut smaller = phone.clone();
        smaller.size = crate::size::ByteSize::from_gb(16);
        let mut repartitioned = phone.clone();
        repartitioned.partitions.pop();
        let mut moved = phone.clone();
        moved.partitions[3].offset += 4096;
        for other in [renamed, smaller, repartitioned, moved, SimStorage::phone_disk(4)] {
            assert!(!same_disk(&phone, &other));
        }
    }

    #[test]
    fn a_script_that_changes_disks_needs_a_disk_to_change() {
        let (dir, loaded) = script("nodisk", "Main\n{\n\tRemovePartition(\"Disk=99, Number=1\");\n}\n");
        let message = prepare(&loaded, &Request { settings: &[], execute: true, online: true, simulate: None }).err().unwrap().to_string();
        assert!(message.contains("declares no '// Requires Disk'") && message.contains("Nothing was done"), "{message}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
