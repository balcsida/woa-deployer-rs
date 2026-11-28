//! The command line front end.

use std::cell::Cell;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;

use crate::error::Error;
use crate::feed;
use crate::functions::{self, Reporter};
use crate::images::{self, Layout, catalog_endpoint};
use crate::isos;
use crate::net::{Net, WinHttp};
use crate::script::check::Severity;
use crate::session::{self, Loaded, Request, describe_disk};
use crate::storage::windows::list_disks;
use crate::storage::{PartitionStyle, type_name};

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
  woa-deployer images <file.wim>                 List the images in a Windows image file
  woa-deployer image builds [search]             List builds of Windows that can be fetched
  woa-deployer image choices <id> [language]     List the languages of a build, or the
                                                 editions it has in one language
  woa-deployer image fetch <id> --language L --edition E [--to DIR]
                                                 Download a build from Microsoft and make
                                                 an image file of it
      --updates            Also download the updates released since (not applied yet)
      --fast               Write the image uncompressed: quicker, more than twice the size
  woa-deployer image assemble <folder> [--to DIR] [--fast]
                                                 Make an image file of a build already downloaded
  woa-deployer image isos                        List ready-made disc images (.iso) of Windows
  woa-deployer image iso <release> [--language L] [--to DIR]
                                                 Get one of them and take the Windows image out
  woa-deployer image unpack <file.iso> [--to DIR]
                                                 Take the Windows image out of a disc image you have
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

impl From<uup::Error> for Failure {
    fn from(error: uup::Error) -> Self {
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
            "images" => images_command(rest),
            "image" => image_command(rest),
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
    let loaded = Loaded::open(&script_path)?;

    // Names given with --set count as defined, so a script can take extra inputs.
    let given: Vec<String> = options.settings.iter().map(|(name, _)| name.clone()).collect();
    let diagnostics = loaded.diagnostics(&given);
    for diagnostic in &diagnostics {
        let kind = if diagnostic.severity == Severity::Error { "error" } else { "warning" };
        eprintln!("{}: {kind}: {}", loaded.source.locate(diagnostic.pos), diagnostic.message);
    }
    if diagnostics.iter().any(|d| d.severity == Severity::Error) {
        return Err(failed("the script has errors and was not run"));
    }

    let request =
        Request { settings: &options.settings, execute, online: !options.flag("--offline"), simulate: options.value("--simulate") };
    let prepared = session::prepare(&loaded, &request)?;

    println!("Script: {}", script_path.display());
    for note in &prepared.notes {
        println!("Note:   {note}");
    }
    if let Some(disk) = &prepared.target {
        println!("Target: {}", describe_disk(disk));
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
    let result = session::run(&loaded, prepared, Box::new(console));
    let summary = format!("{} step(s), {} warning(s)", tally.steps.get(), tally.warnings.get());
    match result {
        Ok(()) if execute => println!(
            "
Finished: {summary}."
        ),
        Ok(()) => println!(
            "
Dry run finished: {summary}. Nothing was changed."
        ),
        Err(error) => {
            let stopped = if execute { "The script stopped" } else { "The dry run stopped" };
            return Err(failed(format!(
                "{error}
{stopped} after {summary}."
            )));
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
    use crate::functions::Builtins;
    use crate::script::{Source, check, parser, requirements};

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

/// Unlike `dism /Get-ImageInfo`, this needs no administrator rights.
fn images_command(args: &[String]) -> Outcome {
    let options = Options::parse(args, &[], &[])?;
    let [file] = options.positional.as_slice() else {
        return Err(usage("images needs exactly one .wim or .esd file"));
    };
    for image in crate::wim::images(Path::new(file))? {
        println!("{}", image.label());
    }
    Ok(ExitCode::SUCCESS)
}

/// Make an image of the files in `files` and say what came of it.
fn assemble_image(files: &Path, destination: &Path, fast: bool) -> Outcome {
    use uup::assemble::{Compression, Part, Step, assemble};
    let interactive = std::io::stdout().is_terminal();
    let mut shown = String::new();
    let compression = if fast { Compression::None } else { Compression::Lzx };
    let layout = Layout::new(destination);
    let assembled = assemble(files, &layout.references(), &layout.image(), compression, &uup::Stop::new(), &mut |step| {
        let line = match step {
            Step::Unpacking { name, number, of } => format!("Preparing package {number} of {of}: {name}"),
            Step::Writing { part: Part::Recovery, percent } => format!("Writing the recovery environment: {percent}%"),
            Step::Writing { part: Part::Windows, percent } => format!("Writing the image of Windows: {percent}%"),
        };
        // One line that is rewritten on a console; in a log, only the lines that say something new.
        let milestone = matches!(step, Step::Writing { percent, .. } if percent % 25 == 0);
        if interactive {
            print!("\r{line:<110}");
            let _ = std::io::stdout().flush();
        } else if line != shown && (milestone || matches!(step, Step::Unpacking { .. })) {
            println!("{line}");
        }
        shown = line;
    })?;
    if interactive {
        println!("\r{:<110}", "");
    }
    for name in &assembled.skipped {
        println!("Left out: {name} (not a package of file contents)");
    }
    println!("Image:    {}", assembled.image.display());
    for image in crate::wim::images(&assembled.image)? {
        println!("          {}", image.label());
    }
    println!("Recovery: {}", assembled.recovery.display());
    println!("\nThe image is the build as it was first released. Updates released since are not");
    println!("in it; Windows Update installs them once Windows is running.");
    Ok(ExitCode::SUCCESS)
}

/// The catalog's answers are kept (see [`uup::Cache`]). Say so when what was
/// printed is not what the catalog says right now: always when it could not
/// be asked, and for a list that grows (`growing`) also when it is merely
/// some minutes old.
fn say_how_old<T>(answer: &uup::Kept<T>, growing: bool) {
    let age = uup::cache::now().saturating_sub(answer.asked);
    match &answer.problem {
        Some(problem) => eprintln!("warning: the catalog could not be asked ({problem}); this is what it said {}", images::ago(age)),
        None if growing && age >= 60 => println!("(as the catalog listed them {})", images::ago(age)),
        None => {}
    }
}

fn image_command(args: &[String]) -> Outcome {
    let options = Options::parse(args, &["--fast", "--updates"], &["--language", "--edition", "--to"])?;
    let positional: Vec<&str> = options.positional.iter().map(String::as_str).collect();
    match positional.as_slice() {
        ["builds", search @ ..] if search.len() <= 1 => {
            let search = search.first().copied().unwrap_or("arm64");
            let mut net = WinHttp::new()?;
            let mut kept = uup::Cache::open(&images::catalog_cache());
            let listed = kept.builds(&mut uup::Catalog::at(&mut net, &catalog_endpoint()), search, images::BUILDS_ASKED_AGAIN)?;
            let builds = &listed.value;
            let complete: Vec<&uup::Build> = builds.iter().filter(|build| build.is_complete()).collect();
            if complete.is_empty() {
                return Err(failed(format!("the catalog lists no build of Windows for '{search}'")));
            }
            for build in complete.iter().take(25) {
                println!("{:<12} {:<6} {}  {}", build.build, build.arch, build.id, build.title);
            }
            if complete.len() > 25 {
                println!("... and {} older ones; narrow the search to see them", complete.len() - 25);
            }
            say_how_old(&listed, true);
            Ok(ExitCode::SUCCESS)
        }
        ["choices", id] => {
            let mut net = WinHttp::new()?;
            let mut kept = uup::Cache::open(&images::catalog_cache());
            let languages = kept.languages(&mut uup::Catalog::at(&mut net, &catalog_endpoint()), id)?;
            for language in &languages.value {
                println!("{:<12} {}", language.code, language.name);
            }
            say_how_old(&languages, false);
            Ok(ExitCode::SUCCESS)
        }
        ["choices", id, language] => {
            let mut net = WinHttp::new()?;
            let mut kept = uup::Cache::open(&images::catalog_cache());
            let editions = kept.editions(&mut uup::Catalog::at(&mut net, &catalog_endpoint()), id, language)?;
            for edition in &editions.value {
                println!("{:<16} {}", edition.code.to_lowercase(), edition.name);
            }
            say_how_old(&editions, false);
            Ok(ExitCode::SUCCESS)
        }
        ["fetch", id] => {
            let (Some(language), Some(edition)) = (options.value("--language"), options.value("--edition")) else {
                return Err(usage("image fetch needs --language and --edition; 'image choices' lists what a build has"));
            };
            let destination = options
                .value("--to")
                .map(PathBuf::from)
                .unwrap_or_else(|| images::default_dir().join(images::folder_name(id, language, edition)));
            let destination = std::path::absolute(&destination).unwrap_or(destination);
            let files = Layout::new(&destination).files();
            let scope = if options.flag("--updates") { uup::Scope::ImageAndUpdates } else { uup::Scope::Image };
            println!("Folder:   {}", destination.display());

            let interactive = std::io::stdout().is_terminal();
            let mut drawn = None;
            let mut net = WinHttp::new()?;
            let (downloader, endpoint) = (uup::Downloader::default(), catalog_endpoint());
            let set = uup::fetch_with(&downloader, &endpoint, &mut net, id, language, edition, scope, &files, &mut |stage| match stage {
                uup::Stage::Asking => println!("Asking the catalog which files to get"),
                uup::Stage::Download(uup::download::Event::Complete { file, fetched }) => {
                    let how = if *fetched { "fetched" } else { "here already" };
                    println!("\r  {:<92} {how}", file.name);
                    drawn = None;
                }
                uup::Stage::Download(uup::download::Event::Retrying { file, reason }) => {
                    println!("\r  {}: {reason}; trying again", file.name)
                }
                uup::Stage::Download(uup::download::Event::Progress { done, total, .. }) => {
                    let percent = if *total > 0 { done * 100 / total } else { 100 };
                    if interactive && drawn != Some(percent) {
                        drawn = Some(percent);
                        print!("\r  {percent:3}% of {}", crate::size::ByteSize(*total));
                        let _ = std::io::stdout().flush();
                    }
                }
                uup::Stage::Download(uup::download::Event::Checking(_)) => {}
            })?;
            println!("\rBuild:    {} ({}, {}, {})", set.title, set.arch, set.language, set.edition);
            println!("Files:    {} files, {}", set.files.len(), crate::size::ByteSize(set.total_size()));
            assemble_image(&files, &destination, options.flag("--fast"))
        }
        ["assemble", folder] => {
            let files = std::path::absolute(folder).unwrap_or_else(|_| PathBuf::from(folder));
            let destination = match options.value("--to") {
                Some(destination) => std::path::absolute(destination).unwrap_or_else(|_| PathBuf::from(destination)),
                None => files.parent().map(Path::to_path_buf).ok_or_else(|| usage("image assemble needs --to DIR for this folder"))?,
            };
            assemble_image(&files, &destination, options.flag("--fast"))
        }
        ["isos"] => {
            let mut net = WinHttp::new()?;
            let listed = isos::list(&mut net, &images::iso_list_address(), &images::iso_list_copy(), images::BUILDS_ASKED_AGAIN)?;
            for release in &listed.releases {
                let how = match &release.files[0].host {
                    isos::Host::Microsoft => "from Microsoft's server".to_string(),
                    isos::Host::Browser(host) => format!("from {host}, with a browser"),
                };
                println!("{}  ({how})", release.label());
                let languages: Vec<&str> = release.files.iter().map(|file| file.language.as_str()).collect();
                println!("    {}", languages.join(", "));
            }
            let age = uup::cache::now().saturating_sub(listed.asked);
            match &listed.problem {
                Some(problem) => eprintln!("warning: the list could not be read ({problem}); this is the copy of {}", images::ago(age)),
                None if age >= 60 => println!("(as listed {})", images::ago(age)),
                None => {}
            }
            Ok(ExitCode::SUCCESS)
        }
        ["iso", wanted] => {
            let mut net = WinHttp::new()?;
            let listed = isos::list(&mut net, &images::iso_list_address(), &images::iso_list_copy(), images::BUILDS_KEPT)?;
            // The release by its name, in full or by a part that only one has.
            let wanted_lower = wanted.to_lowercase();
            let exact: Vec<&isos::Release> = listed
                .releases
                .iter()
                .filter(|release| [release.name.to_lowercase(), release.label().to_lowercase()].contains(&wanted_lower))
                .collect();
            let partly: Vec<&isos::Release> =
                listed.releases.iter().filter(|release| release.label().to_lowercase().contains(&wanted_lower)).collect();
            let release = match (exact.as_slice(), partly.as_slice()) {
                ([release], _) | ([], [release]) => *release,
                (_, []) => return Err(failed(format!("the list has no release called '{wanted}'; 'image isos' shows what it has"))),
                (_, several) => {
                    let names: Vec<String> = several.iter().map(|release| release.label()).collect();
                    return Err(failed(format!("'{wanted}' fits more than one release: {}", names.join("; "))));
                }
            };
            let language = options.value("--language").unwrap_or("English");
            let Some(file) = release.files.iter().find(|file| file.language.eq_ignore_ascii_case(language)) else {
                let languages: Vec<&str> = release.files.iter().map(|file| file.language.as_str()).collect();
                return Err(failed(format!("{} is not listed in '{language}'; it is in: {}", release.label(), languages.join(", "))));
            };
            let keep = options.value("--to").map(PathBuf::from).unwrap_or_else(images::default_dir);
            let keep = std::path::absolute(&keep).unwrap_or(keep);
            println!("Release:  {}, {}", release.label(), file.language);
            if let Some(caution) = &release.caution {
                println!("Note:     {caution}");
            }
            take_from_disc(&mut net, &isos::Disc::Listed(file.clone()), &keep)
        }
        ["unpack", file] => {
            let file = std::path::absolute(file).unwrap_or_else(|_| PathBuf::from(file));
            let keep = options.value("--to").map(PathBuf::from).unwrap_or_else(images::default_dir);
            let keep = std::path::absolute(&keep).unwrap_or(keep);
            take_from_disc(&mut WinHttp::new()?, &isos::Disc::File(file), &keep)
        }
        _ => Err(usage("image needs 'builds', 'choices', 'fetch', 'assemble', 'isos', 'iso' or 'unpack'")),
    }
}

/// Get the Windows image of a disc image into its own folder under `keep`, and say what came of it.
fn take_from_disc(net: &mut WinHttp, disc: &isos::Disc, keep: &Path) -> Outcome {
    let folder = keep.join(isos::folder_name(&disc.name()));
    println!("Folder:   {}", folder.display());
    let interactive = std::io::stdout().is_terminal();
    let mut shown = String::new();
    let look_in = images::download_folders(keep);
    let image = isos::obtain(net, disc, &folder, &look_in, &uup::Stop::new(), &mut |step| {
        // Progress is one line that is rewritten on a console and left out of a log.
        let percent = |done: u64, total: u64| (done * 100).checked_div(total).unwrap_or(0);
        let (line, passing) = match step {
            isos::Step::MadeEarlier(_) => ("The image was taken out of this disc image before; it is used as it is.".to_string(), false),
            isos::Step::Downloading { done, total: Some(total) } => {
                (format!("Downloading: {}% of {}", percent(*done, *total), crate::size::ByteSize(*total)), true)
            }
            isos::Step::Downloading { done, total: None } => (format!("Downloading: {}", crate::size::ByteSize(*done)), true),
            isos::Step::NeedsBrowser { file, host, folders } => {
                let places: Vec<String> = folders.iter().map(|folder| folder.display().to_string()).collect();
                let line = format!(
                    "{host} only gives files to a browser. Download {} there:\n    {}\nWaiting for it to arrive in {} (Ctrl+C to give up)",
                    file.name,
                    file.url,
                    places.join(" or ")
                );
                (line, false)
            }
            isos::Step::Found(path) => (format!("Disc image: {}", path.display()), false),
            isos::Step::Checking { done, total } => (format!("Working out its checksum: {}%", percent(*done, *total)), true),
            isos::Step::Checksum(checksum) => (
                format!(
                    "SHA-256:  {checksum}\n          (nothing vouches for this file; compare this with what Microsoft publishes for it)"
                ),
                false,
            ),
            isos::Step::Taking { done, total } => (format!("Taking the Windows image out: {}%", percent(*done, *total)), true),
        };
        if line == shown {
            return;
        }
        if passing && interactive {
            print!("\r{line:<70}");
            let _ = std::io::stdout().flush();
        } else if !passing {
            println!("{}{line}", if interactive { "\r" } else { "" });
        }
        shown = line;
    })?;
    if interactive {
        println!("\r{:<70}", "");
    }
    println!("Image:    {}", image.display());
    for listed in crate::wim::images(&image)? {
        println!("          {}", listed.label());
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
