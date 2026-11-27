//! The command line front end.

use std::cell::Cell;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;

use crate::error::Error;
use crate::feed;
use crate::functions::{self, Builtins, Context, DISK_CHANGING, ELEVATED, Mode, Reporter, Runner};
use crate::net::{Net, WinHttp};
use crate::platform::{SystemShell, is_elevated};
use crate::script::check::{self, Severity};
use crate::script::requirements::{self, Kind};
use crate::script::{Source, interp, parser};
use crate::storage::sim::SimStorage;
use crate::storage::windows::{WinStorage, drive_letters, list_disks};
use crate::storage::{Disk, PartitionStyle, Storage, type_name};

const USAGE: &str = "\
woa-deployer: deploy Windows on ARM to supported devices

Usage:
  woa-deployer run <script | device> [options]   Run a deployment script
      --set NAME=VALUE     Give the script a value it requires (repeatable)
      --execute            Really do it; without this, only show what would happen
      --yes                With --execute: do not ask for confirmation
      --offline            Dry run without any network lookups
      --simulate PROFILE   Dry run against a made-up disk: phone, blank or blank:<size>
      --feed DIR           Feed folder used to look up a device name
  woa-deployer check [script | folder]...        Check scripts without running them
      --set NAME=VALUE     Treat NAME as a variable the script is given
  woa-deployer feed update [--feed DIR] [--ref BRANCH]
                                                 Download the deployment feed
  woa-deployer feed list [--feed DIR]            List devices in the feed
  woa-deployer disks                             List disks and their partitions
  woa-deployer functions                         List the functions scripts can call

A dry run reads your disks but never changes them.";

/// A problem to report: `usage` problems also print the usage text.
struct Failure {
    usage: bool,
    message: String,
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Failure { usage: false, message: error.to_string() }
    }
}

fn usage(message: impl Into<String>) -> Failure {
    Failure { usage: true, message: message.into() }
}

fn failed(message: impl Into<String>) -> Failure {
    Failure { usage: false, message: message.into() }
}

type Outcome = Result<ExitCode, Failure>;

pub fn main(args: Vec<String>) -> ExitCode {
    let outcome = match args.split_first() {
        None => Err(usage("no command given")),
        Some((command, rest)) => match command.as_str() {
            "run" => run(rest),
            "check" => check_command(rest),
            "feed" => feed_command(rest),
            "disks" => disks_command(rest),
            "functions" => functions_command(rest),
            "help" | "--help" | "-h" | "/?" => {
                println!("{USAGE}");
                Ok(ExitCode::SUCCESS)
            }
            "version" | "--version" | "-V" => {
                println!("woa-deployer {}", env!("CARGO_PKG_VERSION"));
                Ok(ExitCode::SUCCESS)
            }
            other => Err(usage(format!("unknown command '{other}'"))),
        },
    };
    match outcome {
        Ok(code) => code,
        Err(failure) => {
            eprintln!("error: {}", failure.message);
            if failure.usage {
                eprintln!("\n{USAGE}");
                ExitCode::from(2)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}

#[derive(Default)]
struct Options {
    positional: Vec<String>,
    settings: Vec<(String, String)>,
    flags: Vec<String>,
    values: Vec<(String, String)>,
}

impl Options {
    /// Split arguments into positionals, `--flag`s and `--name value` pairs
    /// (also accepted as `--name=value`). Unknown options are errors.
    fn parse(args: &[String], flags: &[&str], valued: &[&str]) -> Result<Options, Failure> {
        let mut options = Options::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let Some(body) = arg.strip_prefix("--") else {
                options.positional.push(arg.clone());
                continue;
            };
            let (name, inline) = match body.split_once('=') {
                Some((name, value)) => (format!("--{name}"), Some(value.to_string())),
                None => (arg.clone(), None),
            };
            if flags.contains(&name.as_str()) {
                if inline.is_some() {
                    return Err(usage(format!("{name} does not take a value")));
                }
                options.flags.push(name);
            } else if name == "--set" || valued.contains(&name.as_str()) {
                let value = match inline {
                    Some(value) => value,
                    None => args.next().cloned().ok_or_else(|| usage(format!("{name} needs a value")))?,
                };
                if name == "--set" {
                    let (key, value) = value.split_once('=').ok_or_else(|| usage(format!("--set expects NAME=VALUE, not '{value}'")))?;
                    options.settings.push((key.trim().to_string(), value.to_string()));
                } else {
                    options.values.push((name, value));
                }
            } else {
                return Err(usage(format!("unknown option '{arg}'")));
            }
        }
        Ok(options)
    }

    fn flag(&self, name: &str) -> bool {
        self.flags.iter().any(|flag| flag == name)
    }

    fn value(&self, name: &str) -> Option<&str> {
        self.values.iter().rev().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }

    fn feed_dir(&self) -> PathBuf {
        self.value("--feed").map(PathBuf::from).unwrap_or_else(feed::default_dir)
    }
}

#[derive(Default)]
struct Tally {
    steps: Cell<usize>,
    warnings: Cell<usize>,
}

/// Prints the run to the console.
struct Console {
    tally: Rc<Tally>,
    interactive: bool,
    /// Last percentage drawn, so the bar is only redrawn when it changes.
    drawn: Option<u32>,
}

impl Console {
    fn clear_progress(&mut self) {
        if self.drawn.take().is_some() {
            print!("\r{:20}\r", "");
        }
    }
}

impl Reporter for Console {
    fn echo(&mut self, text: &str) {
        self.clear_progress();
        println!("\n{text}");
    }

    fn step(&mut self, text: &str) {
        self.clear_progress();
        self.tally.steps.set(self.tally.steps.get() + 1);
        println!("  {text}");
    }

    fn warn(&mut self, text: &str) {
        self.clear_progress();
        self.tally.warnings.set(self.tally.warnings.get() + 1);
        println!("  warning: {text}");
    }

    fn progress(&mut self, fraction: Option<f64>) {
        if !self.interactive {
            return;
        }
        match fraction.map(|fraction| (fraction.clamp(0.0, 1.0) * 100.0) as u32) {
            Some(percent) if percent < 100 => {
                if self.drawn != Some(percent) {
                    self.drawn = Some(percent);
                    print!("\r    {percent:3}%");
                    let _ = std::io::stdout().flush();
                }
            }
            _ => self.clear_progress(),
        }
    }

    fn document(&mut self, title: &str, text: &str) {
        self.clear_progress();
        println!("\n  ---- {title} ----");
        for line in text.lines() {
            println!("  {line}");
        }
        println!("  ---- end of {title} ----");
    }
}

/// Byte counts as a download progress percentage on one console line.
fn download_progress() -> impl FnMut(u64, Option<u64>) {
    let interactive = std::io::stdout().is_terminal();
    let mut drawn = None;
    move |received, total| {
        let percent = total.filter(|total| *total > 0).map(|total| received * 100 / total);
        if interactive && percent != drawn {
            drawn = percent;
            if let Some(percent) = percent {
                print!("\r  {percent:3}%");
                let _ = std::io::stdout().flush();
            }
        }
    }
}

/// A script path, or the name of a device in the feed.
fn resolve_script(target: &str, feed_dir: &Path) -> Result<PathBuf, Failure> {
    let path = Path::new(target);
    if path.is_file() {
        return Ok(path.to_path_buf());
    }
    let looks_like_path = target.contains(['\\', '/', '.']);
    let devices = match feed::load(feed_dir) {
        Ok(devices) => devices,
        Err(_) if looks_like_path => return Err(failed(format!("{target} does not exist"))),
        Err(error) => return Err(failed(format!("'{target}' is not a file, and the feed cannot be used to look it up: {error}"))),
    };
    // A device can be named by its code or its display name. The published
    // feed reuses one code for two devices, so an ambiguous code is an error
    // rather than a silent pick.
    let squash = |text: &str| text.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase();
    let wanted = squash(target);
    let known = || devices.iter().map(|device| format!("{} ({})", device.name, device.code)).collect::<Vec<_>>().join(", ");
    let by_code: Vec<&feed::Device> = devices.iter().filter(|device| squash(&device.code) == wanted).collect();
    let by_name: Vec<&feed::Device> = devices.iter().filter(|device| squash(&device.name) == wanted).collect();
    let device = match (by_name.as_slice(), by_code.as_slice()) {
        ([device], _) | ([], [device]) => *device,
        ([], []) => {
            return Err(failed(format!("'{target}' is neither a script file nor a device in the feed; devices: {}", known())));
        }
        _ => {
            return Err(failed(format!("'{target}' matches more than one device; use the full name. Devices: {}", known())));
        }
    };
    let deployment = device.deployments.first().ok_or_else(|| failed(format!("the feed has no deployment for {}", device.code)))?;
    Ok(feed_dir.join(&deployment.script))
}

fn describe_disk(disk: &Disk) -> String {
    let mut tags = vec![disk.style.name().to_string()];
    if disk.removable {
        tags.push("removable".into());
    }
    if disk.is_system {
        tags.push("holds the running Windows".into());
    }
    format!("disk {} ({}, {}, {})", disk.number, disk.friendly_name, disk.size, tags.join(", "))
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
    fn get(&mut self, url: &str) -> Result<Vec<u8>, Error> {
        Err(Error::msg(format!("{url} was requested during an offline rehearsal")))
    }

    fn download(&mut self, url: &str, _: &Path, _: crate::net::Progress) -> Result<(), Error> {
        Err(Error::msg(format!("{url} was requested during an offline rehearsal")))
    }
}

/// Run the script against a copy of the current disk layout, offline and
/// without starting any tool, so that a script which is bound to fail (no
/// such partition, not enough space, the wrong disk) fails before anything
/// real has been done.
fn rehearse(script: &crate::script::ast::Script, variables: &interp::Variables, base_dir: &Path) -> Result<(), Error> {
    let mut ctx = Context::new(
        Mode::DryRun,
        false,
        base_dir.to_path_buf(),
        Box::new(Quiet),
        Box::new(SimStorage::new(list_disks(), drive_letters())),
        Box::new(SystemShell),
        Box::new(NoNetwork),
    );
    interp::run(script, variables.clone(), &mut Runner { ctx: &mut ctx }).map(|_| ())
}

fn run(args: &[String]) -> Outcome {
    let options = Options::parse(args, &["--execute", "--offline", "--yes"], &["--feed", "--simulate"])?;
    let [target] = options.positional.as_slice() else {
        return Err(usage("run needs exactly one script or device name"));
    };
    let execute = options.flag("--execute");
    if execute && (options.flag("--offline") || options.value("--simulate").is_some()) {
        return Err(usage("--offline and --simulate only apply to dry runs, not to --execute"));
    }

    let script_path = resolve_script(target, &options.feed_dir())?;
    let source = Source::load(&script_path)?;
    let script = parser::parse(&source.text).map_err(|e| failed(source.describe(&e)))?;
    let required = requirements::parse(&source.text).map_err(|e| failed(source.describe(&e)))?;

    // Names given with --set count as defined, so a script can take extra inputs.
    let given: Vec<String> = options.settings.iter().map(|(name, _)| name.clone()).collect();
    let diagnostics = check::check(&script, &required, &given, &Builtins);
    for diagnostic in &diagnostics {
        let kind = if diagnostic.severity == Severity::Error { "error" } else { "warning" };
        eprintln!("{}: {kind}: {}", source.locate(diagnostic.pos), diagnostic.message);
    }
    if diagnostics.iter().any(|d| d.severity == Severity::Error) {
        return Err(failed("the script has errors and was not run"));
    }

    let (variables, notes) = requirements::resolve(&required, &options.settings)?;
    let target_disk = required
        .iter()
        .find(|requirement| requirement.kind == Kind::Disk)
        .and_then(|requirement| variables.get(&requirement.key))
        .and_then(|value| value.to_int().ok())
        .and_then(|number| u32::try_from(number).ok());

    let base_dir = script_path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let base_dir = std::path::absolute(base_dir).unwrap_or_else(|_| base_dir.to_path_buf());

    let storage: Box<dyn Storage> = if execute {
        // Only the disk the script was given can be changed.
        Box::new(target_disk.map_or_else(WinStorage::read_only, WinStorage::for_disk))
    } else {
        let disks = match options.value("--simulate") {
            Some(profile) => vec![SimStorage::profile(profile, target_disk.unwrap_or(0))?],
            None => list_disks(),
        };
        if let Some(number) = target_disk.filter(|number| !disks.iter().any(|disk| disk.number == *number)) {
            return Err(failed(format!(
                "there is no disk {number}; list the disks with 'woa-deployer disks', \
                 or try the script on a made-up disk with --simulate phone or --simulate blank"
            )));
        }
        Box::new(SimStorage::new(disks, drive_letters()))
    };

    if execute {
        if !storage.can_modify() {
            let blocked: Vec<&str> = script.called_names().into_iter().filter(|name| DISK_CHANGING.contains(name)).collect();
            if !blocked.is_empty() {
                return Err(failed(format!(
                    "the script changes a disk ({}) but declares no '// Requires Disk', so there is no disk it may change.\n\
                     Nothing was done.",
                    blocked.join(", ")
                )));
            }
        }
        let privileged = script.called_names().into_iter().any(|name| DISK_CHANGING.contains(&name) || ELEVATED.contains(&name));
        if privileged && !is_elevated() {
            return Err(failed("this script needs administrator rights to run for real; start it from an elevated prompt"));
        }
        // A missing image would otherwise only be noticed after the disk has been repartitioned.
        for requirement in required.iter().filter(|requirement| requirement.kind == Kind::WimFile) {
            let path = variables.get(&format!("{}Path", requirement.key)).map(ToString::to_string).unwrap_or_default();
            if !Path::new(&path).is_file() {
                return Err(failed(format!("the image {path} does not exist. Nothing was done.")));
            }
        }
        rehearse(&script, &variables, &base_dir).map_err(|error| {
            failed(format!("{}\nThe script would fail at this point, so it was not started. Nothing was done.", source.describe(&error)))
        })?;
    }

    println!("Script: {}", script_path.display());
    for note in &notes {
        println!("Note:   {note}");
    }
    let mut storage = storage;
    if let Some(number) = target_disk {
        println!("Target: {}", describe_disk(&storage.disk(number)?));
    }
    if execute {
        if !options.flag("--yes") {
            print!("This runs the script for real. Type 'yes' to continue: ");
            let _ = std::io::stdout().flush();
            let mut answer = String::new();
            let _ = std::io::stdin().read_line(&mut answer);
            if answer.trim() != "yes" {
                return Err(failed("cancelled; nothing was done"));
            }
        }
    } else {
        println!("Mode:   dry run. Nothing is changed; disk operations are applied to a copy of the layout.");
    }

    let tally = Rc::new(Tally::default());
    let console = Console { tally: tally.clone(), interactive: std::io::stdout().is_terminal(), drawn: None };
    let mut ctx = Context::new(
        if execute { Mode::Execute } else { Mode::DryRun },
        !options.flag("--offline"),
        base_dir,
        Box::new(console),
        storage,
        Box::new(SystemShell),
        Box::new(WinHttp::new()?),
    );

    let result = interp::run(&script, variables, &mut Runner { ctx: &mut ctx });
    ctx.reporter.progress(None);
    let summary = format!("{} step(s), {} warning(s)", tally.steps.get(), tally.warnings.get());
    match result {
        Ok(_) if execute => println!("\nFinished: {summary}."),
        Ok(_) => println!("\nDry run finished: {summary}. Nothing was changed."),
        Err(error) => {
            let stopped = if execute { "The script stopped" } else { "The dry run stopped" };
            return Err(failed(format!("{}\n{stopped} after {summary}.", source.describe(&error))));
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// The scripts a `check` argument stands for.
fn scripts_in(path: &Path) -> Result<Vec<PathBuf>, Failure> {
    if path.is_file() {
        return Ok(vec![path.to_path_buf()]);
    }
    if !path.is_dir() {
        return Err(failed(format!("{} does not exist", path.display())));
    }
    if path.join(feed::MANIFEST).is_file() {
        let mut scripts: Vec<PathBuf> =
            feed::load(path)?.iter().flat_map(|device| &device.deployments).map(|deployment| path.join(&deployment.script)).collect();
        scripts.sort();
        scripts.dedup();
        return Ok(scripts);
    }
    fn walk(dir: &Path, found: &mut Vec<PathBuf>) {
        let Ok(items) = std::fs::read_dir(dir) else { return };
        for item in items.flatten() {
            let path = item.path();
            if path.is_dir() {
                walk(&path, found);
            } else if path.file_name().is_some_and(|name| name.eq_ignore_ascii_case("Main.txt")) {
                found.push(path);
            }
        }
    }
    let mut scripts = Vec::new();
    walk(path, &mut scripts);
    scripts.sort();
    Ok(scripts)
}

/// Check one script; returns the number of errors.
fn check_script(path: &Path, given: &[String]) -> usize {
    let report = |location: String, kind: &str, message: String| println!("{location}: {kind}: {message}");
    let source = match Source::load(path) {
        Ok(source) => source,
        Err(error) => {
            report(path.display().to_string(), "error", error.message());
            return 1;
        }
    };
    let parsed = parser::parse(&source.text).and_then(|script| Ok((script, requirements::parse(&source.text)?)));
    let (script, required) = match parsed {
        Ok(parsed) => parsed,
        Err(error) => {
            println!("{}", source.describe(&error).replacen(": ", ": error: ", 1));
            return 1;
        }
    };
    let diagnostics = check::check(&script, &required, given, &Builtins);
    for diagnostic in &diagnostics {
        let kind = if diagnostic.severity == Severity::Error { "error" } else { "warning" };
        report(source.locate(diagnostic.pos), kind, diagnostic.message.clone());
    }
    let errors = diagnostics.iter().filter(|d| d.severity == Severity::Error).count();
    if errors == 0 {
        let functions = script.called_names().into_iter().filter(|name| functions::find(name).is_some()).count();
        println!(
            "{}: ok ({} procedure(s), {} function(s) used, {} requirement(s))",
            path.display(),
            script.procedures.len(),
            functions,
            required.len()
        );
    }
    errors
}

fn check_command(args: &[String]) -> Outcome {
    let options = Options::parse(args, &[], &["--feed"])?;
    let roots: Vec<PathBuf> =
        if options.positional.is_empty() { vec![options.feed_dir()] } else { options.positional.iter().map(PathBuf::from).collect() };
    let mut scripts = Vec::new();
    for root in &roots {
        let found = scripts_in(root)?;
        if found.is_empty() {
            return Err(failed(format!("{} contains no scripts", root.display())));
        }
        scripts.extend(found);
    }
    // As with `run`, names given with --set count as variables the script receives.
    let given: Vec<String> = options.settings.iter().map(|(name, _)| name.clone()).collect();
    let errors: usize = scripts.iter().map(|script| check_script(script, &given)).sum();
    println!("\n{} script(s) checked, {errors} error(s).", scripts.len());
    Ok(if errors == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

fn print_devices(devices: &[feed::Device], dir: &Path) {
    for device in devices {
        println!("{:<12} {}", device.code, device.name);
        for deployment in &device.deployments {
            println!("    {}: {}", deployment.title, deployment.description);
            println!("    {}", dir.join(&deployment.script).display());
        }
    }
}

fn feed_command(args: &[String]) -> Outcome {
    let options = Options::parse(args, &[], &["--feed", "--ref"])?;
    let dir = options.feed_dir();
    match options.positional.as_slice() {
        [action] if action == "update" => {
            let reference = options.value("--ref").unwrap_or("master");
            println!("Downloading {}/{} ({reference}) into {}", feed::FEED_OWNER, feed::FEED_REPOSITORY, dir.display());
            let mut net = WinHttp::new()?;
            let devices = feed::update(&mut net as &mut dyn Net, &dir, reference, &mut download_progress())?;
            println!("\rFeed updated: {} device(s).", devices.len());
            print_devices(&devices, &dir);
            Ok(ExitCode::SUCCESS)
        }
        [action] if action == "list" => {
            print_devices(&feed::load(&dir)?, &dir);
            Ok(ExitCode::SUCCESS)
        }
        _ => Err(usage("feed needs 'update' or 'list'")),
    }
}

fn disks_command(args: &[String]) -> Outcome {
    Options::parse(args, &[], &[])?;
    let disks = list_disks();
    if disks.is_empty() {
        println!("No disks found.");
    }
    for disk in &disks {
        println!("{}", describe_disk(disk));
        if disk.partitions.is_empty() {
            println!("    no partitions{}", if disk.style == PartitionStyle::Raw { " (not initialised)" } else { "" });
        }
        for partition in &disk.partitions {
            let volume = partition.volume.as_ref();
            println!(
                "    {:>3}  {:<30} {:<20} {:>10}  {:<6} {:<16} {}",
                partition.number,
                if partition.name.is_empty() { "-" } else { &partition.name },
                partition.type_guid.map(type_name).unwrap_or_else(|| "-".into()),
                partition.size.to_string(),
                volume.map(|v| v.file_system.as_str()).filter(|fs| !fs.is_empty()).unwrap_or("-"),
                volume.map(|v| v.label.as_str()).filter(|label| !label.is_empty()).unwrap_or("-"),
                partition.root().unwrap_or_default(),
            );
        }
        println!("    free: {}", disk.available());
    }
    Ok(ExitCode::SUCCESS)
}

fn functions_command(args: &[String]) -> Outcome {
    Options::parse(args, &[], &[])?;
    for function in functions::FUNCTIONS {
        println!("{}\n    {}", function.signature(), function.summary);
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn options_are_sorted_into_kinds() {
        let args =
            strings(&["Cityman", "--set", "Disk=3", "--set=WimFile=C:\\a=b.wim", "--execute", "--feed", "D:\\Feed", "--simulate=phone"]);
        let options = Options::parse(&args, &["--execute", "--offline"], &["--feed", "--simulate"]).ok().unwrap();
        assert_eq!(options.positional, ["Cityman"]);
        assert_eq!(options.settings, [("Disk".to_string(), "3".to_string()), ("WimFile".to_string(), "C:\\a=b.wim".to_string())]);
        assert!(options.flag("--execute") && !options.flag("--offline"));
        assert_eq!((options.value("--feed"), options.value("--simulate")), (Some("D:\\Feed"), Some("phone")));
    }

    #[test]
    fn option_mistakes_are_usage_errors() {
        for bad in [&["--bogus"][..], &["--set", "novalue"], &["--feed"], &["--execute=yes"], &["--set"]] {
            let result = Options::parse(&strings(bad), &["--execute"], &["--feed"]);
            assert!(result.is_err_and(|failure| failure.usage), "{bad:?} should be a usage error");
        }
    }
}
