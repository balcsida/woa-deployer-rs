//! What the window shows and collects, without any window: the choices in
//! its lists, how a slider maps to a number, the words of the confirmation,
//! what is offered when fetching an image, and the command line one copy of
//! the program hands to another.

use std::path::{Path, PathBuf};

use uup::{Build, Choice};

use crate::feed::Device;
use crate::images::{BUILDS_ASKED_AGAIN, ago, day};
use crate::isos::{Host, IsoFile, Release};
use crate::script::requirements::Kind;
use crate::size::ByteSize;
use crate::storage::sim::SimStorage;
use crate::storage::{Disk, PartitionStyle};

/// How the program was started.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Launch {
    /// The script to select.
    pub script: Option<PathBuf>,
    /// The feed folder, when it is not the usual one.
    pub feed: Option<PathBuf>,
    /// Values for the script, as `--set NAME=VALUE`.
    pub settings: Vec<(String, String)>,
    /// Start deploying straight away (still asking for confirmation).
    pub deploy: bool,
}

pub const USAGE: &str = "\
woa-deployer-gui [options]

  --script FILE       Select this script
  --set NAME=VALUE    Fill in a value the script needs (repeatable)
  --feed DIR          Use the device list in this folder
  --deploy            Start deploying; the confirmation is still shown";

impl Launch {
    pub fn parse(args: &[String]) -> Result<Launch, String> {
        let mut launch = Launch::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let (name, inline) = match arg.split_once('=') {
                Some((name, value)) if name.starts_with("--") => (name, Some(value.to_string())),
                _ => (arg.as_str(), None),
            };
            let mut value = || inline.clone().or_else(|| args.next().cloned()).ok_or_else(|| format!("{name} needs a value"));
            match name {
                "--script" => launch.script = Some(PathBuf::from(value()?)),
                "--feed" => launch.feed = Some(PathBuf::from(value()?)),
                "--set" => {
                    let pair = value()?;
                    let (key, value) = pair.split_once('=').ok_or_else(|| format!("--set expects NAME=VALUE, not '{pair}'"))?;
                    launch.settings.push((key.trim().to_string(), value.to_string()));
                }
                "--deploy" if inline.is_none() => launch.deploy = true,
                _ => return Err(format!("unknown option '{arg}'")),
            }
        }
        Ok(launch)
    }

    /// The arguments that start the program this way; `parse` reads them back.
    pub fn arguments(&self) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(script) = &self.script {
            args.extend(["--script".to_string(), script.display().to_string()]);
        }
        if let Some(feed) = &self.feed {
            args.extend(["--feed".to_string(), feed.display().to_string()]);
        }
        for (name, value) in &self.settings {
            args.extend(["--set".to_string(), format!("{name}={value}")]);
        }
        if self.deploy {
            args.push("--deploy".to_string());
        }
        args
    }
}

/// Join arguments into one command line that Windows splits back into the
/// same arguments, whatever spaces, quotes and backslashes they contain.
pub fn command_line(args: &[String]) -> String {
    let mut line = String::new();
    for arg in args {
        if !line.is_empty() {
            line.push(' ');
        }
        if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '"']) {
            line.push_str(arg);
            continue;
        }
        // Backslashes are literal except before a quote, where each must be
        // doubled; that includes the quote that closes the argument.
        line.push('"');
        let mut backslashes = 0;
        for c in arg.chars() {
            match c {
                '\\' => backslashes += 1,
                '"' => {
                    line.extend(std::iter::repeat_n('\\', backslashes + 1));
                    backslashes = 0;
                }
                _ => backslashes = 0,
            }
            line.push(c);
        }
        line.extend(std::iter::repeat_n('\\', backslashes));
        line.push('"');
    }
    line
}

/// One line of the device list.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub label: String,
    pub description: String,
    pub script: PathBuf,
}

/// The device list of a feed kept in `feed_dir`.
pub fn feed_entries(devices: &[Device], feed_dir: &Path) -> Vec<Entry> {
    let mut entries = Vec::new();
    for device in devices {
        for deployment in &device.deployments {
            let label = if device.deployments.len() > 1 && !deployment.title.is_empty() {
                format!("{} \u{2013} {}", device.name, deployment.title)
            } else {
                device.name.clone()
            };
            let description = [deployment.title.as_str(), deployment.description.as_str()]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(": ");
            entries.push(Entry { label, description, script: feed_dir.join(&deployment.script) });
        }
    }
    entries
}

/// A script that was opened from a file rather than picked from the feed.
pub fn file_entry(script: &Path) -> Entry {
    // The end of the path says most about which script it is, and is what a
    // narrow list would cut off, so it goes first.
    let name = |path: &Path| path.file_name().map(|name| name.to_string_lossy().into_owned());
    let label = match (script.parent(), name(script)) {
        (Some(folder), Some(file)) => match name(folder) {
            Some(folder_name) => format!("{folder_name}\\{file}  ({})", folder.display()),
            None => script.display().to_string(),
        },
        _ => script.display().to_string(),
    };
    Entry { label, description: "A script opened from a file.".to_string(), script: script.to_path_buf() }
}

/// Whether two paths name the same file, as far as their spelling tells.
pub fn same_path(a: &Path, b: &Path) -> bool {
    let normal =
        |path: &Path| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()).to_string_lossy().replace('/', "\\").to_lowercase();
    normal(a) == normal(b)
}

/// One line of a disk list.
#[derive(Debug, Clone, PartialEq)]
pub struct DiskChoice {
    pub disk: Disk,
    /// The simulation profile, for a made-up disk.
    pub simulated: Option<&'static str>,
}

impl DiskChoice {
    /// What identifies the choice across refreshes of the list, and on the
    /// command line: the disk number, or `sim:<profile>`.
    pub fn key(&self) -> String {
        match self.simulated {
            Some(profile) => format!("sim:{profile}"),
            None => self.disk.number.to_string(),
        }
    }

    pub fn label(&self) -> String {
        let disk = &self.disk;
        if self.simulated.is_some() {
            return format!("{}, {} \u{2013} for dry runs only", disk.friendly_name, disk.size);
        }
        let style = if disk.style == PartitionStyle::Raw { "not initialised" } else { disk.style.name() };
        let mut details = vec![disk.size.to_string(), style.to_string()];
        if disk.removable {
            details.push("removable".into());
        }
        details.push(match disk.partitions.len() {
            0 => "no partitions".to_string(),
            1 => "1 partition".to_string(),
            count => format!("{count} partitions"),
        });
        format!("Disk {}: {} \u{2013} {}", disk.number, disk.friendly_name, details.join(", "))
    }
}

/// The disks a script may be pointed at: every real disk except the one
/// Windows runs from, then two made-up ones for trying a script out.
pub fn disk_choices(disks: &[Disk]) -> Vec<DiskChoice> {
    let mut choices: Vec<DiskChoice> =
        disks.iter().filter(|disk| !disk.is_system).map(|disk| DiskChoice { disk: disk.clone(), simulated: None }).collect();
    // Numbers no real disk has, so a simulated disk cannot be mistaken for one.
    let free = disks.iter().map(|disk| disk.number + 1).max().unwrap_or(0);
    choices.push(DiskChoice { disk: SimStorage::phone_disk(free), simulated: Some("phone") });
    choices.push(DiskChoice { disk: SimStorage::blank_disk(free + 1, ByteSize::from_gb(32)), simulated: Some("blank") });
    choices
}

/// How a slider's positions map to the numbers of a requirement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Scale {
    pub min: f64,
    pub max: f64,
    pub step: f64,
}

/// More positions than this and a slider is no use.
const MAX_POSITIONS: f64 = 2000.0;

impl Scale {
    /// The scale for a numeric requirement; `None` when it is not numeric or
    /// its range is too wide for a slider.
    pub fn of(kind: &Kind) -> Option<(Scale, f64)> {
        match *kind {
            Kind::Double { min, default, max } => {
                let on_grid = |step: f64| [min, default, max].iter().all(|v| ((v - min) / step - ((v - min) / step).round()).abs() < 1e-6);
                let step = [1.0, 0.5, 0.25, 0.1, 0.05, 0.01]
                    .into_iter()
                    .find(|step| on_grid(*step) && (max - min) / step >= 10.0)
                    .or_else(|| [1.0, 0.5, 0.25, 0.1, 0.05, 0.01].into_iter().find(|step| on_grid(*step)))
                    .unwrap_or(0.01);
                ((max - min) / step <= MAX_POSITIONS).then_some((Scale { min, max, step }, default))
            }
            Kind::Int { min, default, max } => {
                let span = (max as f64) - (min as f64);
                (span <= MAX_POSITIONS).then_some((Scale { min: min as f64, max: max as f64, step: 1.0 }, default as f64))
            }
            _ => None,
        }
    }

    /// Number of the last slider position; the first is 0.
    pub fn positions(&self) -> i32 {
        ((self.max - self.min) / self.step).round() as i32
    }

    pub fn position(&self, value: f64) -> i32 {
        (((value - self.min) / self.step).round() as i32).clamp(0, self.positions())
    }

    pub fn value(&self, position: i32) -> f64 {
        (self.min + f64::from(position.clamp(0, self.positions())) * self.step).min(self.max)
    }

    /// The value as the user sees it and as the script is given it: as many
    /// decimals as it needs and no more.
    pub fn text(&self, value: f64) -> String {
        let text = format!("{value:.2}");
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    }

    /// The value with the range it can be moved in: `16   (14 to 25)`.
    pub fn caption(&self, value: f64) -> String {
        format!("{}   ({} to {})", self.text(value), self.text(self.min), self.text(self.max))
    }
}

/// The question asked before a script runs for real: a heading and details.
pub fn confirmation(target: Option<&Disk>, images: &[String]) -> (String, String) {
    let Some(disk) = target else {
        return (
            "Run this script for real?".to_string(),
            "The script names no disk, so it cannot change one, but it may download files and change the boot configuration it is pointed at."
                .to_string(),
        );
    };
    let mut details = format!("{}, {}", disk.friendly_name, disk.size);
    if disk.removable {
        details.push_str(", removable");
    }
    let names: Vec<&str> = disk
        .partitions
        .iter()
        .map(|partition| if partition.name.is_empty() { partition.label() } else { partition.name.as_str() })
        .filter(|name| !name.is_empty())
        .collect();
    const SHOWN: usize = 8;
    details.push_str(&match (disk.partitions.len(), names.len()) {
        (0, _) => "\nIt has no partitions.".to_string(),
        (count, 0) => format!("\nIt has {count} partition(s), none of them named."),
        (count, _) if count > SHOWN => format!("\nIts {count} partitions include {}.", names[..names.len().min(SHOWN)].join(", ")),
        (_, _) => format!("\nPartitions: {}.", names.join(", ")),
    });
    for image in images {
        details.push_str(&format!("\nImage: {image}"));
    }
    details.push_str(
        "\n\nThe script will change the partitions on this disk and may erase what is on it. \
         This cannot be undone. Make sure it is the right disk.",
    );
    (format!("Deploy to disk {}?", disk.number), details)
}

/// What the search for builds starts out with: the release of Windows 10
/// that still gets updates, and that fetching was tried with.
pub const FIRST_SEARCH: &str = "Windows 10, version 22H2";

/// The question to put to the catalog for what the user typed. These
/// devices run nothing but ARM64, so that is always part of it.
pub fn build_search(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.to_ascii_lowercase().contains("arm64") { text } else { format!("{text} arm64").trim().to_string() }
}

/// The builds worth offering, in the catalog's order (newest first): whole
/// builds of Windows for ARM64. The catalog also lists updates, which an
/// image cannot be made of, and may answer with other processors.
pub fn offered_builds(builds: Vec<Build>) -> Vec<Build> {
    builds.into_iter().filter(|build| build.is_complete() && build.arch.eq_ignore_ascii_case("arm64")).collect()
}

/// What a build is called: its release and its version number. Microsoft
/// titles a whole build of Windows a "feature update", after the way it
/// reaches a computer that runs an older one; here that would only raise
/// the question whether it is all of Windows. It is.
pub fn build_name(title: &str, version: &str) -> String {
    let title = title.trim();
    let mut name = title.strip_prefix("Feature update to ").unwrap_or(title).to_string();
    if !version.is_empty() && !name.contains(version) {
        name.push_str(&format!(" ({version})"));
    }
    name
}

/// One line of the list of builds: its name and when it appeared.
pub fn build_label(build: &Build) -> String {
    let name = build_name(&build.title, &build.build);
    match build.created {
        Some(created) => format!("{name}  \u{2013}  {}", day(created)),
        None => name,
    }
}

/// The words above the list of builds. The catalog's answers are kept, so
/// the list may be older than the moment it is shown at: `age` is how old in
/// seconds, when that is known, and `unreachable` says that it is this old
/// because the catalog could not be asked.
pub fn builds_heading(age: Option<u64>, unreachable: bool) -> String {
    heading("&Builds of Windows for ARM64, newest first", age, unreachable, "the catalog cannot be asked now")
}

/// The same for the list of ready-made disc images.
pub fn discs_heading(age: Option<u64>, unreachable: bool) -> String {
    heading("&Disc images of Windows for ARM64", age, unreachable, "the list cannot be read now")
}

fn heading(what: &str, age: Option<u64>, unreachable: bool, why: &str) -> String {
    match (age, unreachable) {
        (Some(age), true) => format!("{what} (listed {}; {why}):", ago(age)),
        // Younger than this, and asking outright would not get a newer list either.
        (Some(age), false) if age >= BUILDS_ASKED_AGAIN.as_secs() => format!("{what} (listed {}):", ago(age)),
        _ => format!("{what}:"),
    }
}

/// One line of the list of disc images: the release and where its files are.
pub fn release_label(release: &Release) -> String {
    let from = match release.files.first().map(|file| &file.host) {
        Some(Host::Microsoft) => "from Microsoft's server".to_string(),
        Some(Host::Browser(host)) => format!("from {host}, with a browser"),
        None => String::new(),
    };
    format!("{}  \u{2013}  {from}", release.label())
}

/// Which language of a release to select before the user has chosen: the
/// one chosen last time if the release has it, else English, else the first.
pub fn first_language(files: &[IsoFile], last: Option<&str>) -> Option<usize> {
    let find = |wanted: &str| files.iter().position(|file| file.language.eq_ignore_ascii_case(wanted));
    last.and_then(find).or_else(|| find("English")).or(if files.is_empty() { None } else { Some(0) })
}

/// What there is to know about a disc image before fetching it.
pub fn disc_note(release: &Release, file: &IsoFile) -> String {
    let mut note = match &file.host {
        Host::Microsoft => "From Microsoft's own server, several gigabytes. The Windows image is taken out of the disc image; which of \
                            its editions to use is chosen afterwards, in the main window."
            .to_string(),
        Host::Browser(host) => format!(
            "Kept at {host}, which only gives files to a browser: Fetch opens its page in yours, and the file is taken from your \
             Downloads folder once it has arrived. Nothing vouches for such a file; its checksum is shown so that you can compare it."
        ),
    };
    if let Some(caution) = &release.caution {
        let short: String = caution.chars().take(220).collect();
        note.push_str(&format!(" The list warns: {short}{}", if short.len() < caution.len() { "\u{2026}" } else { "" }));
    }
    note
}

/// One line of a list of languages or editions: `English (United Kingdom)  (en-gb)`.
pub fn choice_label(choice: &Choice) -> String {
    let code = choice.code.to_lowercase();
    if choice.name.eq_ignore_ascii_case(&code) { code } else { format!("{}  ({code})", choice.name) }
}

/// Which of `choices` to select before the user has chosen: the one chosen
/// last time if it is offered, else the first of `preferred` that is, else
/// the first.
pub fn first_choice(choices: &[Choice], last: Option<&str>, preferred: &[String]) -> Option<usize> {
    let find = |code: &str| choices.iter().position(|choice| choice.code.eq_ignore_ascii_case(code));
    last.and_then(find).or_else(|| preferred.iter().find_map(|code| find(code))).or(if choices.is_empty() { None } else { Some(0) })
}

/// Text for a multi-line edit control, which wants `\r\n` between lines.
pub fn edit_text(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feed::Deployment;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn a_launch_survives_the_trip_through_its_arguments() {
        let launch = Launch {
            script: Some(PathBuf::from(r"C:\My Feed\Devices\Lumia\950 XL\Main.txt")),
            feed: Some(PathBuf::from(r"D:\Feed\")),
            settings: vec![
                ("Disk".into(), "3".into()),
                ("WimFile".into(), r"C:\Images\a=b\install.wim".into()),
                ("Note".into(), r#"say "hi" \"#.into()),
                ("Empty".into(), String::new()),
            ],
            deploy: true,
        };
        assert_eq!(Launch::parse(&launch.arguments()).unwrap(), launch);
        assert_eq!(Launch::parse(&[]).unwrap(), Launch::default());
        assert_eq!(
            Launch::parse(&strings(&["--script=a.txt", "--set=Disk=sim:phone"])).unwrap().settings,
            [("Disk".into(), "sim:phone".into())]
        );
        for bad in [&["--bogus"][..], &["--set", "novalue"], &["--script"], &["--deploy=1"], &["stray"]] {
            assert!(Launch::parse(&strings(bad)).is_err(), "{bad:?}");
        }
    }

    /// Ask Windows itself to split a command line.
    fn split(line: &str) -> Vec<String> {
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::UI::Shell::CommandLineToArgvW;
        let wide: Vec<u16> = line.encode_utf16().chain([0]).collect();
        let mut count = 0;
        // SAFETY: `wide` is NUL-terminated; the result is an array of `count`
        // NUL-terminated strings, freed once below.
        unsafe {
            let parts = CommandLineToArgvW(wide.as_ptr(), &mut count);
            assert!(!parts.is_null());
            let result = (0..count as usize)
                .map(|i| {
                    let part = *parts.add(i);
                    let length = (0..).find(|n| *part.add(*n) == 0).unwrap();
                    String::from_utf16_lossy(std::slice::from_raw_parts(part, length))
                })
                .collect();
            LocalFree(parts.cast());
            result
        }
    }

    #[test]
    fn windows_splits_a_command_line_back_into_the_same_arguments() {
        let args = strings(&[
            "--script",
            r"C:\My Feed\Main.txt",
            r"C:\ends in a backslash\",
            r#"say "hi""#,
            r#"back\\slashes\" and quote"#,
            "",
            "plain",
            r"C:\plain\path\",
            "tab\tinside",
        ]);
        let line = command_line(&args);
        // CommandLineToArgvW treats the first item as the program name, with other rules.
        assert_eq!(split(&format!("program.exe {line}"))[1..], args[..], "{line}");
        assert_eq!(command_line(&strings(&["--deploy", "--set", "Disk=3"])), "--deploy --set Disk=3");
    }

    #[test]
    fn the_device_list_names_each_deployment() {
        let deployment =
            |title: &str, script: &str| Deployment { title: title.into(), description: "Does it".into(), script: script.into() };
        let devices = [
            Device { code: "A".into(), name: "Alpha".into(), deployments: vec![deployment("Standard", r"Devices\A\Main.txt")] },
            Device { code: "B".into(), name: "Beta".into(), deployments: vec![deployment("Card", "b1.txt"), deployment("", "b2.txt")] },
            Device { code: "C".into(), name: "Gamma".into(), deployments: vec![] },
        ];
        let entries = feed_entries(&devices, Path::new(r"C:\Feed"));
        assert_eq!(entries.iter().map(|e| e.label.as_str()).collect::<Vec<_>>(), ["Alpha", "Beta \u{2013} Card", "Beta"]);
        assert_eq!(entries[0].description, "Standard: Does it");
        assert_eq!(entries[2].description, "Does it");
        assert_eq!(entries[0].script, Path::new(r"C:\Feed\Devices\A\Main.txt"));
        assert!(same_path(Path::new(r"C:\Feed\devices/a\MAIN.txt"), &entries[0].script));
        assert_eq!(file_entry(Path::new(r"C:\Scripts\My phone\Main.txt")).label, r"My phone\Main.txt  (C:\Scripts\My phone)");
        assert_eq!(file_entry(Path::new(r"C:\Main.txt")).label, r"C:\Main.txt");
        assert!(!same_path(Path::new(r"C:\Feed\Devices\B\Main.txt"), &entries[0].script));
    }

    #[test]
    fn the_system_disk_is_not_offered_and_made_up_disks_are() {
        let mut system = SimStorage::phone_disk(0);
        system.is_system = true;
        let mut card = SimStorage::blank_disk(2, ByteSize::from_gb(64));
        card.friendly_name = "Generic Card Reader".into();
        let choices = disk_choices(&[system, card]);
        assert_eq!(choices.iter().map(DiskChoice::key).collect::<Vec<_>>(), ["2", "sim:phone", "sim:blank"]);
        assert_eq!(choices[0].label(), "Disk 2: Generic Card Reader \u{2013} 64 GB, not initialised, removable, no partitions");
        assert!(choices[1].label().ends_with("for dry runs only"), "{}", choices[1].label());
        assert_eq!((choices[1].disk.number, choices[2].disk.number), (3, 4));
        assert_eq!(disk_choices(&[]).len(), 2);
    }

    #[test]
    fn sliders_cover_the_range_in_sensible_steps() {
        let (scale, default) = Scale::of(&Kind::Double { min: 14.0, default: 16.0, max: 25.0 }).unwrap();
        assert_eq!((scale.step, scale.positions(), scale.position(default)), (1.0, 11, 2));
        assert_eq!((scale.value(0), scale.value(11), scale.value(99)), (14.0, 25.0, 25.0));
        assert_eq!(scale.text(scale.value(3)), "17");
        assert_eq!(scale.caption(16.0), "16   (14 to 25)");

        let (fine, default) = Scale::of(&Kind::Double { min: 0.5, default: 1.25, max: 2.0 }).unwrap();
        assert_eq!((fine.step, fine.positions()), (0.05, 30));
        assert_eq!(
            (fine.text(2.0), fine.text(0.5), fine.text(100.0), fine.text(0.0)),
            ("2".into(), "0.5".into(), "100".into(), "0".into())
        );
        assert_eq!(fine.text(fine.value(fine.position(default))), "1.25");

        let (halves, _) = Scale::of(&Kind::Double { min: 0.0, default: 2.5, max: 8.0 }).unwrap();
        assert_eq!((halves.step, halves.text(2.5)), (0.5, "2.5".to_string()));

        let (whole, default) = Scale::of(&Kind::Int { min: -2, default: 0, max: 3 }).unwrap();
        assert_eq!((whole.positions(), whole.position(default), whole.text(whole.value(0))), (5, 2, "-2".to_string()));
        assert!(Scale::of(&Kind::Int { min: 0, default: 0, max: 1_000_000 }).is_none());
        assert!(Scale::of(&Kind::Disk).is_none());
    }

    #[test]
    fn the_confirmation_names_the_disk_and_what_is_on_it() {
        let phone = SimStorage::phone_disk(3);
        let (heading, details) = confirmation(Some(&phone), &[r"C:\install.wim, image 2".to_string()]);
        assert_eq!(heading, "Deploy to disk 3?");
        assert!(
            details.starts_with("Simulated phone (mass storage mode), 31.27 GB, removable\nPartitions: DPP, EFIESP, MainOS, Data."),
            "{details}"
        );
        assert!(details.contains("\nImage: C:\\install.wim, image 2\n") && details.contains("cannot be undone"), "{details}");

        let blank = SimStorage::blank_disk(1, ByteSize::from_gb(8));
        assert!(confirmation(Some(&blank), &[]).1.contains("It has no partitions."));
        assert!(confirmation(None, &[]).0.contains("for real"));
        assert_eq!(edit_text("a\nb\r\nc"), "a\r\nb\r\nc");
    }

    fn build(title: &str, number: &str, arch: &str, created: Option<u64>) -> Build {
        Build { id: "14a71780-0e53-4d34-a7a0-7a5b9eba8d63".into(), title: title.into(), build: number.into(), arch: arch.into(), created }
    }

    #[test]
    fn only_whole_builds_for_these_devices_are_offered() {
        assert_eq!(build_search("  Windows 10,   version 22H2 "), "Windows 10, version 22H2 arm64");
        assert_eq!(build_search("19045 ARM64"), "19045 ARM64");
        assert_eq!(build_search(""), "arm64");
        assert_eq!(build_search(FIRST_SEARCH), "Windows 10, version 22H2 arm64");

        let offered = offered_builds(vec![
            build("Feature update to Windows 10, version 22H2 (19045.7850)", "19045.7850", "arm64", Some(1_794_592_871)),
            build("Cumulative Update for Windows 10 Version 22H2 (19045.7846)", "19045.7846", "arm64", Some(1_794_581_781)),
            build("Feature update to Windows 10, version 22H2 (19045.7850)", "19045.7850", "amd64", Some(1_794_592_871)),
            build("Windows 10 Insider Preview", "21390.1", "ARM64", None),
        ]);
        assert_eq!(
            offered.iter().map(build_label).collect::<Vec<_>>(),
            ["Windows 10, version 22H2 (19045.7850)  \u{2013}  2026-11-13", "Windows 10 Insider Preview (21390.1)"]
        );
        assert_eq!(build_name(&offered[0].title, &offered[0].build), "Windows 10, version 22H2 (19045.7850)");
        assert_eq!(build_name(" Windows 11, version 24H2 ", ""), "Windows 11, version 24H2");
    }

    #[test]
    fn disc_images_are_described_by_where_they_come_from() {
        let releases = crate::isos::parse(crate::isos::tests::PAGE_TEXT);
        let labels: Vec<String> = releases.iter().map(release_label).collect();
        assert_eq!(
            labels,
            [
                "Windows 11 Consumer 25H2 (26200.6584)  \u{2013}  from Microsoft's server",
                "Windows 11 Consumer 26H1 (28000.3501)  \u{2013}  from zerofs.link, with a browser",
                "Windows 10 Business 22H2 (19045.5854)  \u{2013}  from buzzheavier.com, with a browser",
            ]
        );
        let windows_10 = &releases[2];
        assert_eq!(first_language(&windows_10.files, None), Some(0), "English when nothing was chosen before");
        assert_eq!(first_language(&windows_10.files, Some("german")), Some(2));
        assert_eq!(first_language(&windows_10.files, Some("Klingon")), Some(0));
        assert_eq!(first_language(&releases[0].files, None), Some(1));
        assert_eq!(first_language(&[], Some("English")), None);

        assert!(disc_note(&releases[0], &releases[0].files[1]).starts_with("From Microsoft's own server"));
        let hosted = disc_note(windows_10, &windows_10.files[0]);
        assert!(hosted.starts_with("Kept at buzzheavier.com, which only gives files to a browser") && hosted.contains("Nothing vouches"));
        assert!(!hosted.contains("The list warns"));
        let warned = disc_note(&releases[1], &releases[1].files[0]);
        assert!(
            warned.ends_with("The list warns: The 26H1 release is intended solely for certain devices. We do not recommend installing it.")
        );
        assert_eq!(discs_heading(None, false), "&Disc images of Windows for ARM64:");
        assert_eq!(discs_heading(Some(7200), true), "&Disc images of Windows for ARM64 (listed 2 hours ago; the list cannot be read now):");
    }

    #[test]
    fn the_heading_says_how_old_a_kept_list_is() {
        assert_eq!(builds_heading(None, false), "&Builds of Windows for ARM64, newest first:");
        assert_eq!(builds_heading(Some(30), false), "&Builds of Windows for ARM64, newest first:");
        assert_eq!(builds_heading(Some(599), false), "&Builds of Windows for ARM64, newest first:");
        assert_eq!(builds_heading(Some(5 * 3600), false), "&Builds of Windows for ARM64, newest first (listed 5 hours ago):");
        assert_eq!(
            builds_heading(Some(3 * 86_400), true),
            "&Builds of Windows for ARM64, newest first (listed 3 days ago; the catalog cannot be asked now):"
        );
        assert_eq!(
            builds_heading(Some(20), true),
            "&Builds of Windows for ARM64, newest first (listed a moment ago; the catalog cannot be asked now):"
        );
    }

    #[test]
    fn the_choice_made_last_time_is_offered_first() {
        let choice = |code: &str, name: &str| Choice { code: code.into(), name: name.into() };
        let languages =
            [choice("de-de", "German"), choice("en-gb", "English (United Kingdom)"), choice("en-us", "English (United States)")];
        let preferred = ["hu-hu".to_string(), "en-us".to_string()];
        assert_eq!(first_choice(&languages, Some("EN-GB"), &preferred), Some(1));
        assert_eq!(first_choice(&languages, Some("fr-fr"), &preferred), Some(2), "what is not offered cannot be chosen again");
        assert_eq!(first_choice(&languages, None, &preferred), Some(2));
        assert_eq!(first_choice(&languages, None, &[]), Some(0));
        assert_eq!(first_choice(&[], Some("en-gb"), &preferred), None);
        assert_eq!(choice_label(&languages[1]), "English (United Kingdom)  (en-gb)");
        assert_eq!(choice_label(&choice("PROFESSIONAL", "Windows Pro")), "Windows Pro  (professional)");
        assert_eq!(choice_label(&choice("CORE", "core")), "core");
    }
}
