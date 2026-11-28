//! The work the window hands to other threads, and the events they send back.
//!
//! Nothing here knows about windows: a job is given a [`Sink`] and reports
//! through it, so the same code can be driven by a test.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

use uup::assemble::{Compression, Part, Step, assemble};
use uup::catalog::patiently;
use uup::{Build, Cache, Catalog, Choice, Downloader, Kept, Scope, Stage, Stop, Transport};

use crate::feed::{self, Device};
use crate::functions::Reporter;
use crate::gui::model;
use crate::images::{self, Layout, catalog_endpoint};
use crate::isos::{self, Disc, Release, Step as DiscStep};
use crate::net::{Net, WinHttp};
use crate::script::check::Severity;
use crate::script::requirements::Kind;
use crate::session::{self, Loaded, Request, describe_disk};
use crate::size::ByteSize;
use crate::storage::Disk;
use crate::storage::windows::list_disks;
use crate::wim;

/// Something a job wants the window to know or to ask the user.
pub enum Event {
    /// Text for the log; may hold several lines.
    Line(String),
    /// Progress of the current step, from 0 to 1 when known.
    Progress(Option<f64>),
    /// What is going on right now, for the status line.
    Status(String),
    /// A document the script wants the user to see.
    Document { title: String, text: String },
    /// A page the user has to visit with their browser, by its address.
    OpenPage(String),
    /// The question before a real run. The job waits for the answer.
    Confirm { heading: String, details: String, answer: Sender<bool> },
    /// The machine's disks, read afresh.
    Disks(Vec<Disk>),
    /// The device list was downloaded, or could not be.
    Feed(Result<Vec<Device>, String>),
    /// A script run has ended.
    Finished(Finish),
    /// Fetching an image has ended.
    Fetched(Fetched),
}

pub struct Finish {
    pub execute: bool,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Done {
        steps: usize,
        warnings: usize,
    },
    /// The user said no at the confirmation; nothing was done.
    Cancelled,
    Failed(String),
}

/// Where a job's events go. Called from the job's thread.
pub type Sink = Arc<dyn Fn(Event) + Send + Sync>;

/// One run of a script.
#[derive(Debug, Clone)]
pub struct Job {
    pub script: PathBuf,
    pub settings: Vec<(String, String)>,
    pub execute: bool,
    pub online: bool,
    pub simulate: Option<String>,
}

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) {
    // A thread that cannot be started is reported by the job never finishing;
    // there is nothing more useful to do when the system is that short of resources.
    let _ = std::thread::Builder::new().name(name.to_string()).spawn(work);
}

/// Read the disks and send them as [`Event::Disks`].
pub fn read_disks(sink: Sink) {
    spawn("disks", move || sink(Event::Disks(list_disks())));
}

/// Download the device list into `dir` and send the result as [`Event::Feed`].
pub fn update_feed(sink: Sink, dir: PathBuf) {
    spawn("feed", move || {
        sink(Event::Line(format!(
            "Downloading the device list from github.com/{}/{} into {}",
            feed::FEED_OWNER,
            feed::FEED_REPOSITORY,
            dir.display()
        )));
        let mut shown = None;
        let mut progress = |received: u64, total: Option<u64>| {
            let percent = total.filter(|total| *total > 0).map(|total| (received * 100 / total).min(100));
            if percent != shown {
                shown = percent;
                sink(Event::Progress(percent.map(|percent| percent as f64 / 100.0)));
            }
        };
        let result = WinHttp::new().and_then(|mut net| feed::update(&mut net as &mut dyn Net, &dir, "master", &mut progress));
        sink(Event::Feed(result.map_err(|error| error.to_string())));
    });
}

/// Run a script and send what happens, ending with [`Event::Finished`].
pub fn run_script(sink: Sink, job: Job) {
    spawn("script", move || {
        // A panic must not leave the window waiting for a job that will never end.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&sink, &job)))
            .unwrap_or_else(|_| Outcome::Failed("the program ran into an internal error and stopped the script".to_string()));
        sink(Event::Finished(Finish { execute: job.execute, outcome }));
    });
}

#[derive(Default)]
struct Tally {
    steps: Cell<usize>,
    warnings: Cell<usize>,
}

/// Turns what the script reports into events.
struct Report {
    sink: Sink,
    tally: Rc<Tally>,
    /// Last progress sent, in percent, so a busy download does not flood the window.
    shown: Option<Option<u32>>,
}

impl Reporter for Report {
    fn echo(&mut self, text: &str) {
        (self.sink)(Event::Line(format!("\n{text}")));
    }

    fn step(&mut self, text: &str) {
        self.tally.steps.set(self.tally.steps.get() + 1);
        (self.sink)(Event::Line(format!("  {text}")));
    }

    fn warn(&mut self, text: &str) {
        self.tally.warnings.set(self.tally.warnings.get() + 1);
        (self.sink)(Event::Line(format!("  warning: {text}")));
    }

    fn progress(&mut self, fraction: Option<f64>) {
        let percent = fraction.map(|fraction| (fraction.clamp(0.0, 1.0) * 100.0) as u32);
        if self.shown != Some(percent) {
            self.shown = Some(percent);
            (self.sink)(Event::Progress(percent.map(|percent| f64::from(percent) / 100.0)));
        }
    }

    fn document(&mut self, title: &str, text: &str) {
        (self.sink)(Event::Line(format!("  showing {title}")));
        (self.sink)(Event::Document { title: title.to_string(), text: text.to_string() });
    }
}

fn run(sink: &Sink, job: &Job) -> Outcome {
    let line = |text: String| sink(Event::Line(text));
    let failed = |error: crate::error::Error| Outcome::Failed(error.to_string());

    let loaded = match Loaded::open(&job.script) {
        Ok(loaded) => loaded,
        Err(error) => return failed(error),
    };
    let given: Vec<String> = job.settings.iter().map(|(name, _)| name.clone()).collect();
    let diagnostics = loaded.diagnostics(&given);
    for diagnostic in &diagnostics {
        let kind = if diagnostic.severity == Severity::Error { "error" } else { "warning" };
        line(format!("{}: {kind}: {}", loaded.source.locate(diagnostic.pos), diagnostic.message));
    }
    if diagnostics.iter().any(|d| d.severity == Severity::Error) {
        return Outcome::Failed("The script has errors and was not run.".to_string());
    }

    let request = Request { settings: &job.settings, execute: job.execute, online: job.online, simulate: job.simulate.as_deref() };
    let prepared = match session::prepare(&loaded, &request) {
        Ok(prepared) => prepared,
        Err(error) => return failed(error),
    };

    line(format!("Script: {}", job.script.display()));
    for note in &prepared.notes {
        line(format!("Note:   {note}"));
    }
    if let Some(disk) = &prepared.target {
        line(format!("Target: {}", describe_disk(disk)));
    }
    if job.execute {
        let images: Vec<String> = loaded
            .requirements
            .iter()
            .filter(|requirement| requirement.kind == Kind::WimFile)
            .filter_map(|requirement| {
                let path = prepared.variables.get(&format!("{}Path", requirement.key))?;
                let index = prepared.variables.get(&format!("{}Index", requirement.key))?;
                Some(format!("{path}, image {index}"))
            })
            .collect();
        let (heading, details) = model::confirmation(prepared.target.as_ref(), &images);
        let (answer, reply) = channel();
        sink(Event::Confirm { heading, details, answer });
        // No answer means the window is gone, which is a no.
        if !reply.recv().unwrap_or(false) {
            return Outcome::Cancelled;
        }
        line("Mode:   for real.".to_string());
    } else {
        line("Mode:   dry run. Nothing is changed; disk operations are applied to a copy of the layout.".to_string());
    }

    let tally = Rc::new(Tally::default());
    let report = Report { sink: sink.clone(), tally: tally.clone(), shown: None };
    let result = session::run(&loaded, prepared, Box::new(report));
    let (steps, warnings) = (tally.steps.get(), tally.warnings.get());
    match result {
        Ok(()) => Outcome::Done { steps, warnings },
        Err(error) => {
            let stopped = if job.execute { "The script stopped" } else { "The dry run stopped" };
            Outcome::Failed(format!("{error}\n{stopped} after {}.", summary(steps, warnings)))
        }
    }
}

/// `18 steps, 1 warning`.
pub fn summary(steps: usize, warnings: usize) -> String {
    let count = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    format!("{}, {}", count(steps, "step", "steps"), count(warnings, "warning", "warnings"))
}

/// The closing line for the log and the status bar.
pub fn closing(finish: &Finish) -> String {
    match (&finish.outcome, finish.execute) {
        (Outcome::Done { steps, warnings }, true) => format!("Finished: {}.", summary(*steps, *warnings)),
        (Outcome::Done { steps, warnings }, false) => {
            format!("Dry run finished: {}. Nothing was changed.", summary(*steps, *warnings))
        }
        (Outcome::Cancelled, _) => "Cancelled. Nothing was done.".to_string(),
        (Outcome::Failed(message), _) => format!("error: {message}"),
    }
}

// --- fetching an image ---------------------------------------------------------

/// Something to ask the catalog while the user chooses what to fetch.
#[derive(Debug, Clone, PartialEq)]
pub enum Question {
    /// Which builds match these words? `again` when the user asks for the
    /// list outright, which makes do with a less old answer than merely
    /// opening the window does.
    Builds { search: String, again: bool },
    /// Which languages is this build offered in?
    Languages(String),
    /// Which editions is this build offered in, in this language?
    Editions { id: String, language: String },
    /// Which ready-made disc images are there? (See [`crate::isos`].)
    Discs { again: bool },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    Builds(Vec<Build>),
    Languages(Vec<Choice>),
    Editions(Vec<Choice>),
    Discs(Vec<Release>),
}

/// Where the answers come from.
#[derive(Debug, Clone)]
pub struct Sources {
    /// The address of the catalog of builds.
    pub catalog: String,
    /// The address of the list of disc images, and the file a copy of it is kept in.
    pub discs: String,
    pub discs_copy: PathBuf,
}

impl Sources {
    /// The ones the program uses unless it is told otherwise.
    pub fn standard() -> Sources {
        Sources { catalog: catalog_endpoint(), discs: images::iso_list_address(), discs_copy: images::iso_list_copy() }
    }
}

/// An answer and how it was come by. The catalog's answers are kept from
/// one run of the program to the next (see [`Cache`]), so this need not be
/// what the catalog says right now.
#[derive(Debug, Clone, PartialEq)]
pub struct Answered {
    pub answer: Answer,
    /// When the catalog said so, in seconds since 1970.
    pub asked: u64,
    /// Set when the catalog could not be asked now and the answer is an
    /// older one for that reason: why it could not.
    pub problem: Option<String>,
}

/// What comes back for a [`Question`]. The ticket is the number the question
/// was asked under, so that an answer nobody waits for any more can be told.
pub enum CatalogEvent {
    /// The catalog asked for patience; the question is put again after this many seconds.
    Waiting {
        ticket: u64,
        seconds: u64,
    },
    Answered {
        ticket: u64,
        result: Result<Answered, String>,
    },
}

/// Where the answers to questions go. Called from the thread that asks.
pub type CatalogSink = Arc<dyn Fn(CatalogEvent) + Send + Sync>;

/// Put a question to the catalog and send what comes of it. Requesting
/// `stop` withdraws the question: nothing more is sent for it.
pub fn ask_catalog(sink: CatalogSink, ticket: u64, question: Question, stop: Stop) {
    spawn("catalog", move || {
        let sources = Sources::standard();
        let mut cache = Cache::open(&images::catalog_cache());
        let result = WinHttp::new().map_err(|error| error.to_string()).and_then(|mut net| {
            let mut on_wait = |seconds| sink(CatalogEvent::Waiting { ticket, seconds });
            patiently(&stop, &mut on_wait, &mut || answer(&mut net, &sources, &mut cache, &question)).map_err(|error| error.to_string())
        });
        if !stop.requested() {
            sink(CatalogEvent::Answered { ticket, result });
        }
    });
}

/// Answer a question: from what the catalog said before where that will do,
/// else by asking it.
fn answer(transport: &mut dyn Transport, sources: &Sources, cache: &mut Cache, question: &Question) -> uup::Result<Answered> {
    fn answered<T>(kept: Kept<T>, answer: impl FnOnce(T) -> Answer) -> Answered {
        Answered { answer: answer(kept.value), asked: kept.asked, problem: kept.problem.map(|problem| problem.to_string()) }
    }
    if let Question::Discs { again } = question {
        let fresh = if *again { images::BUILDS_ASKED_AGAIN } else { images::BUILDS_KEPT };
        let listed = isos::list(transport, &sources.discs, &sources.discs_copy, fresh)?;
        let problem = listed.problem.map(|problem| problem.to_string());
        return Ok(Answered { answer: Answer::Discs(listed.releases), asked: listed.asked, problem });
    }
    let mut catalog = Catalog::at(transport, &sources.catalog);
    Ok(match question {
        Question::Builds { search, again } => {
            let fresh = if *again { images::BUILDS_ASKED_AGAIN } else { images::BUILDS_KEPT };
            let kept = cache.builds(&mut catalog, &model::build_search(search), fresh)?;
            answered(kept, |builds| Answer::Builds(model::offered_builds(builds)))
        }
        Question::Languages(id) => answered(cache.languages(&mut catalog, id)?, Answer::Languages),
        Question::Editions { id, language } => answered(cache.editions(&mut catalog, id, language)?, Answer::Editions),
        Question::Discs { .. } => unreachable!("answered above"),
    })
}

/// One image to fetch.
#[derive(Debug, Clone)]
pub struct ImageJob {
    pub id: String,
    pub language: String,
    pub edition: String,
    /// The folder this build has to itself (see [`Layout`]).
    pub folder: PathBuf,
    /// Write the image uncompressed: quicker, more than twice the size.
    pub fast: bool,
    /// Requesting this ends the job; what was downloaded is kept.
    pub stop: Stop,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Fetched {
    /// The image is there.
    Done {
        image: PathBuf,
    },
    /// The user asked for it to stop.
    Stopped,
    Failed(String),
}

/// Fetch an image and send what happens, ending with [`Event::Fetched`].
pub fn fetch_image(sink: Sink, job: ImageJob) {
    spawn("image", move || {
        let work = || {
            let downloader = Downloader { stop: job.stop.clone(), ..Downloader::default() };
            let mut net = WinHttp::new().map_err(|error| uup::Error::msg(error.to_string()))?;
            fetch(&sink, &job, &mut net, &catalog_endpoint(), &downloader)
        };
        // A panic must not leave the window waiting for a job that will never end.
        let fetched = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)) {
            Ok(Ok(image)) => Fetched::Done { image },
            Ok(Err(uup::Error::Stopped)) => Fetched::Stopped,
            Ok(Err(error)) => Fetched::Failed(error.to_string()),
            Err(_) => Fetched::Failed("the program ran into an internal error while fetching the image".to_string()),
        };
        sink(Event::Fetched(fetched));
    });
}

/// Say what an image file holds.
fn describe(sink: &Sink, layout: &Layout) {
    sink(Event::Line(format!("Image:  {}", layout.image().display())));
    for image in wim::images(&layout.image()).unwrap_or_default() {
        sink(Event::Line(format!("        {}", image.label())));
    }
}

/// An image made by an earlier fetch, if `layout` holds one that is complete.
fn made_earlier(layout: &Layout) -> bool {
    // The image gets its name only once it is written to the end, and the
    // recovery environment is written before it.
    layout.recovery().is_file() && wim::images(&layout.image()).is_ok_and(|images| !images.is_empty())
}

fn fetch(sink: &Sink, job: &ImageJob, transport: &mut dyn Transport, endpoint: &str, downloader: &Downloader) -> uup::Result<PathBuf> {
    use uup::download::Event as Download;
    let line = |text: String| sink(Event::Line(text));
    let status = |text: String| sink(Event::Status(text));
    let layout = Layout::new(&job.folder);
    line(format!("Folder: {}", layout.root.display()));
    job.stop.check()?;
    if made_earlier(&layout) {
        line("This build was fetched before; its image is used as it is. To fetch it afresh, delete the folder.".to_string());
        describe(sink, &layout);
        return Ok(layout.image());
    }

    // The files. Progress arrives far more often than a window can show it.
    sink(Event::Progress(None));
    let (mut permille, mut told) = (u64::MAX, None::<Instant>);
    let files = layout.files();
    let mut on_wait = |seconds| status(format!("The catalog limits how often it may be asked. Asking again in {seconds} s\u{2026}"));
    let set = patiently(&job.stop, &mut on_wait, &mut || {
        uup::fetch_with(downloader, endpoint, &mut *transport, &job.id, &job.language, &job.edition, Scope::Image, &files, &mut |stage| {
            match stage {
                Stage::Asking => {
                    line("Asking the catalog which files to get".to_string());
                    status("Asking the catalog which files to get\u{2026}".to_string());
                }
                Stage::Download(Download::Checking(file)) => status(format!("Checking {}\u{2026}", file.name)),
                Stage::Download(Download::Complete { file, fetched }) => {
                    line(format!("  {}  ({})", file.name, if *fetched { "fetched" } else { "here already" }));
                }
                Stage::Download(Download::Retrying { file, reason }) => line(format!("  {}: {reason}; trying again", file.name)),
                Stage::Download(Download::Progress { done, total, .. }) => {
                    let now = if *total > 0 { done * 1000 / total } else { 1000 };
                    if now != permille {
                        permille = now;
                        sink(Event::Progress(Some(now as f64 / 1000.0)));
                    }
                    if done == total || told.is_none_or(|told| told.elapsed() >= Duration::from_millis(250)) {
                        told = Some(Instant::now());
                        status(format!("Downloading: {} of {}", ByteSize(*done), ByteSize(*total)));
                    }
                }
            }
        })
    })?;
    line(format!("Build:  {} ({}, {}, {})", model::build_name(&set.title, &set.build), set.arch, set.language, set.edition));
    line(format!("Files:  {} files, {}", set.files.len(), ByteSize(set.total_size())));

    // The image.
    let compression = if job.fast { Compression::None } else { Compression::Lzx };
    let mut shown = String::new();
    let mut announced = None;
    let assembled = assemble(&files, &layout.references(), &layout.image(), compression, &job.stop, &mut |step| {
        let (phase, heading, text, fraction) = match step {
            Step::Unpacking { name, number, of } => (
                0,
                "Preparing the packages",
                format!("Preparing package {number} of {of}: {name}"),
                (*number - 1) as f64 / (*of).max(1) as f64,
            ),
            Step::Writing { part: Part::Recovery, percent } => (
                1,
                "Writing the recovery environment",
                format!("Writing the recovery environment: {percent}%"),
                f64::from(*percent) / 100.0,
            ),
            Step::Writing { part: Part::Windows, percent } => {
                (2, "Writing the image of Windows", format!("Writing the image of Windows: {percent}%"), f64::from(*percent) / 100.0)
            }
        };
        if announced != Some(phase) {
            announced = Some(phase);
            line(heading.to_string());
        }
        if text != shown {
            sink(Event::Progress(Some(fraction)));
            status(text.clone());
            shown = text;
        }
    })?;
    for name in &assembled.skipped {
        line(format!("Left out: {name} (not a package of file contents)"));
    }
    describe(sink, &layout);
    line(
        "The image is the build as it was first released. Updates released since are not in it; \
          Windows Update installs them once Windows is running."
            .to_string(),
    );
    Ok(assembled.image)
}

/// One disc image to get a Windows image from.
#[derive(Debug, Clone)]
pub struct DiscJob {
    pub disc: Disc,
    /// The folder the image gets to itself.
    pub folder: PathBuf,
    /// Where a disc image that a browser downloads is looked for.
    pub look_in: Vec<PathBuf>,
    /// Requesting this ends the job.
    pub stop: Stop,
}

/// Get the Windows image of a disc image and send what happens, ending with [`Event::Fetched`].
pub fn fetch_disc(sink: Sink, job: DiscJob) {
    spawn("disc", move || {
        let work = || {
            let mut net = WinHttp::new().map_err(|error| uup::Error::msg(error.to_string()))?;
            take_disc(&sink, &job, &mut net)
        };
        // A panic must not leave the window waiting for a job that will never end.
        let fetched = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)) {
            Ok(Ok(image)) => Fetched::Done { image },
            Ok(Err(uup::Error::Stopped)) => Fetched::Stopped,
            Ok(Err(error)) => Fetched::Failed(error.to_string()),
            Err(_) => Fetched::Failed("the program ran into an internal error while fetching the image".to_string()),
        };
        sink(Event::Fetched(fetched));
    });
}

fn take_disc(sink: &Sink, job: &DiscJob, transport: &mut dyn Transport) -> uup::Result<PathBuf> {
    let line = |text: String| sink(Event::Line(text));
    let status = |text: String| sink(Event::Status(text));
    line(format!("Folder: {}", job.folder.display()));
    sink(Event::Progress(None));
    // Progress arrives far more often than a window can show it.
    let mut shown = String::new();
    let mut progress = |text: String, done: u64, total: u64| {
        if text != shown {
            sink(Event::Progress(Some(if total > 0 { done as f64 / total as f64 } else { 0.0 })));
            status(text.clone());
            shown = text;
        }
    };
    let percent = |done: u64, total: u64| (done * 100).checked_div(total).unwrap_or(0);
    let image = isos::obtain(transport, &job.disc, &job.folder, &job.look_in, &job.stop, &mut |step| match step {
        DiscStep::MadeEarlier(_) => {
            line("The image was taken out of this disc image before; it is used as it is. To do it afresh, delete the folder.".to_string());
        }
        DiscStep::Downloading { done, total: Some(total) } => {
            // In steps of a hundredth of a gigabyte, which is often enough.
            let text = format!("Downloading from Microsoft's server: {} of {}", ByteSize(done / 10_000_000 * 10_000_000), ByteSize(*total));
            progress(text, *done, *total);
        }
        DiscStep::Downloading { done, total: None } => {
            progress(format!("Downloading from Microsoft's server: {}", ByteSize(done / 10_000_000 * 10_000_000)), 0, 0);
        }
        DiscStep::NeedsBrowser { file, host, folders } => {
            let places: Vec<String> = folders.iter().map(|folder| folder.display().to_string()).collect();
            line(format!("{host} only gives files to a browser, so its page for this file is being opened in yours:"));
            line(format!("  {}", file.url));
            line(format!("Download {} there. It is taken from {} as soon as it has arrived.", file.name, places.join(" or ")));
            line("(If you keep it somewhere else, press Stop fetching and choose the file with Browse\u{2026})".to_string());
            sink(Event::OpenPage(file.url.clone()));
            sink(Event::Progress(None));
            status(format!("Waiting for {} to arrive\u{2026}", file.name));
        }
        DiscStep::Found(path) => line(format!("Disc image: {}", path.display())),
        DiscStep::Checking { done, total } => {
            progress(format!("Working out the checksum of the disc image: {}%", percent(*done, *total)), *done, *total);
        }
        DiscStep::Checksum(checksum) => {
            line(format!("SHA-256: {checksum}"));
            line(
                "Nothing vouches for this file. To be sure it is the one Microsoft made, compare this checksum with the one \
                  Microsoft publishes for it."
                    .to_string(),
            );
        }
        DiscStep::Taking { done, total } => {
            progress(format!("Taking the Windows image out of the disc image: {}%", percent(*done, *total)), *done, *total);
        }
    })?;
    line(format!("Image:  {}", image.display()));
    for listed in wim::images(&image).unwrap_or_default() {
        line(format!("        {}", listed.label()));
    }
    Ok(image)
}

/// The closing line for the log and the status bar when fetching has ended.
pub fn fetch_closing(fetched: &Fetched) -> String {
    const KEPT: &str = "What was downloaded is kept: fetching the same build again continues from there.";
    match fetched {
        Fetched::Done { image } => format!("The image is ready: {}", file_name(image)),
        Fetched::Stopped => format!("Stopped. {KEPT}"),
        Fetched::Failed(message) => format!("error: {message}\n{KEPT}"),
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::mpsc::Receiver;

    use super::*;

    /// A sink that keeps the log lines and hands the other events on.
    fn collector() -> (Sink, Arc<Mutex<Vec<String>>>, Receiver<Event>) {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let (events, received) = channel();
        let events = Mutex::new(events);
        let kept = lines.clone();
        let sink: Sink = Arc::new(move |event| match event {
            Event::Line(text) => kept.lock().unwrap().push(text),
            Event::Progress(_) | Event::Status(_) => {}
            other => events.lock().unwrap().send(other).unwrap(),
        });
        (sink, lines, received)
    }

    fn scratch(name: &str, script: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("woa-deployer-worker-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Main.txt"), script).unwrap();
        dir
    }

    fn job(dir: &std::path::Path, settings: &[(&str, &str)], execute: bool, simulate: Option<&str>) -> Job {
        Job {
            script: dir.join("Main.txt"),
            settings: settings.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            execute,
            online: false,
            simulate: simulate.map(str::to_string),
        }
    }

    fn finished(events: &Receiver<Event>) -> Finish {
        loop {
            match events.recv_timeout(std::time::Duration::from_secs(30)).expect("the job should finish") {
                Event::Finished(finish) => return finish,
                Event::Confirm { .. } => panic!("an unexpected confirmation"),
                _ => {}
            }
        }
    }

    #[test]
    fn a_dry_run_reports_its_steps_and_finishes() {
        let dir = scratch(
            "dry",
            "// Requires Disk \"Disk\" As \"The phone\"\nMain\n{\n\t'Looking'\n\tRemovePartition(\"Disk={Disk}, Name='Data'\");\n}\n",
        );
        let (sink, lines, events) = collector();
        run_script(sink, job(&dir, &[("Disk", "5")], false, Some("phone")));
        let finish = finished(&events);
        assert_eq!(finish.outcome, Outcome::Done { steps: 1, warnings: 0 });
        assert_eq!(closing(&finish), "Dry run finished: 1 step, 0 warnings. Nothing was changed.");
        let lines = lines.lock().unwrap();
        assert!(lines[0].starts_with("Script: ") && lines[1].starts_with("Target: disk 5 (Simulated phone"), "{lines:?}");
        assert!(lines[2].starts_with("Mode:   dry run"), "{lines:?}");
        assert_eq!(lines[3], "\nLooking");
        assert!(lines[4].starts_with("  remove partition 4 'Data' of disk 5"), "{lines:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn problems_end_the_run_with_an_explanation() {
        let dir = scratch("bad", "Main\n{\n\tNoSuchFunction();\n}\n");
        let (sink, lines, events) = collector();
        run_script(sink.clone(), job(&dir, &[], false, None));
        assert_eq!(finished(&events).outcome, Outcome::Failed("The script has errors and was not run.".into()));
        assert!(lines.lock().unwrap()[0].contains("Main.txt:3:"), "{:?}", lines.lock().unwrap());

        std::fs::write(dir.join("Main.txt"), "Main\n{\n\t'Trying'\n\tFail(\"no luck\");\n}\n").unwrap();
        run_script(sink.clone(), job(&dir, &[], false, None));
        let finish = finished(&events);
        let Outcome::Failed(message) = &finish.outcome else { panic!("{:?}", finish.outcome) };
        assert!(message.contains("no luck") && message.ends_with("The dry run stopped after 0 steps, 0 warnings."), "{message}");
        assert!(closing(&finish).starts_with("error: "));

        run_script(sink, job(&dir.join("nowhere"), &[], false, None));
        assert!(matches!(finished(&events).outcome, Outcome::Failed(message) if message.contains("cannot read")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A script that needs no administrator rights and changes no disk can
    /// run for real anywhere, which exercises the confirmation.
    #[test]
    fn a_real_run_waits_for_the_answer_and_respects_a_no() {
        let dir = scratch("real", "Main\n{\n\t'Copying'\n\tCopy(\"from.txt\", \"to.txt\");\n}\n");
        std::fs::write(dir.join("from.txt"), "payload").unwrap();
        let (sink, lines, events) = collector();

        let answer_with = |reply: bool| {
            run_script(sink.clone(), job(&dir, &[], true, None));
            match events.recv_timeout(std::time::Duration::from_secs(30)).unwrap() {
                Event::Confirm { heading, answer, .. } => {
                    assert_eq!(heading, "Run this script for real?");
                    answer.send(reply).unwrap();
                }
                _ => panic!("the confirmation should come first"),
            }
            finished(&events)
        };

        let finish = answer_with(false);
        assert_eq!(finish.outcome, Outcome::Cancelled);
        assert_eq!(closing(&finish), "Cancelled. Nothing was done.");
        assert!(!dir.join("to.txt").exists());

        let finish = answer_with(true);
        assert_eq!(finish.outcome, Outcome::Done { steps: 1, warnings: 0 });
        assert_eq!(closing(&finish), "Finished: 1 step, 0 warnings.");
        assert_eq!(std::fs::read_to_string(dir.join("to.txt")).unwrap(), "payload");
        assert!(lines.lock().unwrap().iter().any(|line| line == "Mode:   for real."));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_closed_window_counts_as_a_no() {
        let dir = scratch("gone", "Main\n{\n\tCopy(\"from.txt\", \"to.txt\");\n}\n");
        std::fs::write(dir.join("from.txt"), "payload").unwrap();
        let (sink, _lines, events) = collector();
        run_script(sink, job(&dir, &[], true, None));
        match events.recv_timeout(std::time::Duration::from_secs(30)).unwrap() {
            Event::Confirm { answer, .. } => drop(answer),
            _ => panic!("the confirmation should come first"),
        }
        assert_eq!(finished(&events).outcome, Outcome::Cancelled);
        assert!(!dir.join("to.txt").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    // --- fetching an image -------------------------------------------------------

    const ID: &str = "14a71780-0e53-4d34-a7a0-7a5b9eba8d63";
    const CATALOG: &str = "https://catalog.example";
    const DISCS: &str = "https://list.example/discs.md";

    fn sources(folder: &Path) -> Sources {
        Sources { catalog: CATALOG.to_string(), discs: DISCS.to_string(), discs_copy: folder.join("discs.md") }
    }

    /// A network made of a table of pages.
    #[derive(Default)]
    struct Pages {
        pages: HashMap<String, (u16, String)>,
        asked: Vec<String>,
    }

    impl Transport for Pages {
        fn get(
            &mut self,
            url: &str,
            _from: u64,
            head: &mut dyn FnMut(&uup::Head) -> uup::Result<()>,
            data: &mut dyn FnMut(&[u8]) -> uup::Result<()>,
        ) -> uup::Result<()> {
            self.asked.push(url.to_string());
            let Some((status, body)) = self.pages.get(url) else {
                return Err(uup::Error::Network(format!("{url}: the server could not be reached")));
            };
            head(&uup::Head { status: *status, length: Some(body.len() as u64) })?;
            data(body.as_bytes())
        }
    }

    #[test]
    fn the_catalog_is_asked_for_what_these_devices_can_run() {
        let mut net = Pages::default();
        net.pages.insert(
            format!("{CATALOG}/listid.php?search=Windows%2010%2C%20version%2022H2%20arm64&sortByDate=1"),
            (
                200,
                format!(
                    r#"{{"response":{{"builds":{{
                    "0":{{"title":"Cumulative Update for Windows 10 Version 22H2 (19045.7846)","build":"19045.7846","arch":"arm64","created":1794581781,"uuid":"3bb0402e-c62d-44f2-9d59-1f01908546b5"}},
                    "1":{{"title":"Feature update to Windows 10, version 22H2 (19045.7850)","build":"19045.7850","arch":"arm64","created":1794592871,"uuid":"{ID}"}},
                    "2":{{"title":"Feature update to Windows 10, version 22H2 (19045.7850)","build":"19045.7850","arch":"amd64","created":1794592872,"uuid":"dd0b681a-0acf-4e5d-a628-d638a0f9f4e4"}}}}}}}}"#
                ),
            ),
        );
        net.pages.insert(
            format!("{CATALOG}/listlangs.php?id={ID}"),
            (
                200,
                r#"{"response":{"langList":["hu-hu","en-gb"],"langFancyNames":{"hu-hu":"Hungarian","en-gb":"English (United Kingdom)"}}}"#
                    .into(),
            ),
        );
        net.pages.insert(
            format!("{CATALOG}/listeditions.php?id={ID}&lang=en-gb"),
            (200, r#"{"response":{"editionList":["CORE","PROFESSIONAL"],"editionFancyNames":{"CORE":"Windows Home","PROFESSIONAL":"Windows Pro"}}}"#.into()),
        );

        let kept = fetch_scratch("answers").join("catalog.json");
        let sources = sources(kept.parent().unwrap());
        let mut cache = Cache::open(&kept);
        let builds_question = Question::Builds { search: model::FIRST_SEARCH.into(), again: false };
        let first = answer(&mut net, &sources, &mut cache, &builds_question).unwrap();
        let Answer::Builds(builds) = &first.answer else { panic!() };
        assert_eq!(builds.iter().map(|build| build.id.as_str()).collect::<Vec<_>>(), [ID], "no updates, no other processors");
        assert!(first.problem.is_none() && first.asked > 0);
        let Answer::Languages(languages) = answer(&mut net, &sources, &mut cache, &Question::Languages(ID.into())).unwrap().answer else {
            panic!()
        };
        assert_eq!(
            languages.iter().map(model::choice_label).collect::<Vec<_>>(),
            ["English (United Kingdom)  (en-gb)", "Hungarian  (hu-hu)"]
        );
        let question = Question::Editions { id: ID.into(), language: "en-gb".into() };
        let Answer::Editions(editions) = answer(&mut net, &sources, &mut cache, &question).unwrap().answer else { panic!() };
        assert_eq!(editions.iter().map(|edition| edition.code.as_str()).collect::<Vec<_>>(), ["CORE", "PROFESSIONAL"]);
        assert_eq!(net.asked.len(), 3);
        assert!(answer(&mut net, &sources, &mut cache, &Question::Builds { search: "nothing like it".into(), again: true }).is_err());
        assert_eq!(net.asked.len(), 4);

        // Another run of the program, and the catalog is gone: what it said is still known.
        let mut down = Pages::default();
        let mut cache = Cache::open(&kept);
        let again = Question::Builds { search: model::FIRST_SEARCH.into(), again: true };
        for question in [&builds_question, &again, &Question::Languages(ID.into()), &question] {
            let answered = answer(&mut down, &sources, &mut cache, question).unwrap();
            assert!(answered.problem.is_none() && answered.asked == first.asked, "{question:?}");
        }
        assert_eq!(answer(&mut down, &sources, &mut cache, &builds_question).unwrap().answer, first.answer, "still without updates");
        assert!(down.asked.is_empty(), "nobody was asked: {:?}", down.asked);

        // Days later the list of builds is due to be asked for again; the
        // catalog still being gone, the old list is given, with the reason.
        cache.clock = Some(first.asked + 3 * 24 * 3600);
        let old = answer(&mut down, &sources, &mut cache, &builds_question).unwrap();
        assert_eq!((&old.answer, old.asked), (&first.answer, first.asked));
        assert!(old.problem.as_deref().is_some_and(|problem| problem.contains("could not be reached")), "{:?}", old.problem);
        assert_eq!(down.asked.len(), 1);
        std::fs::remove_dir_all(kept.parent().unwrap()).unwrap();
    }

    #[test]
    fn disc_images_are_listed_and_turned_into_a_windows_image() {
        use crate::iso::tests::{Server, disc_image};
        let folder = fetch_scratch("discs");
        std::fs::create_dir_all(&folder).unwrap();
        let sources = sources(&folder);
        let mut server = Server::default();
        server.files.insert(DISCS.to_string(), crate::isos::tests::PAGE_TEXT.as_bytes().to_vec());
        let mut cache = Cache::open(&folder.join("catalog.json"));
        let listed = answer(&mut server, &sources, &mut cache, &Question::Discs { again: false }).unwrap();
        let Answer::Discs(releases) = &listed.answer else { panic!() };
        assert_eq!(releases.len(), 3);
        // The list is kept, like the catalog's answers.
        let again = answer(&mut Server::default(), &sources, &mut cache, &Question::Discs { again: false }).unwrap();
        assert!(again.answer == listed.answer && again.problem.is_none());

        // A file that only a browser can get: the window is told to open its
        // page, and the file is taken once it is where browsers put things.
        let xml = "<WIM><IMAGE INDEX=\"1\"><TOTALBYTES>9800000000</TOTALBYTES><WINDOWS><ARCH>12</ARCH>\
                   <VERSION><BUILD>19045</BUILD></VERSION></WINDOWS><NAME>Windows 10 Pro</NAME></IMAGE></WIM>";
        let hosted = releases[2].files[0].clone();
        let downloads = folder.join("Downloads");
        std::fs::create_dir_all(&downloads).unwrap();
        let job = DiscJob {
            disc: Disc::Listed(hosted.clone()),
            folder: folder.join("made"),
            look_in: vec![downloads.clone()],
            stop: Stop::new(),
        };
        let (sink, lines, events) = collector();
        let (hosted_file, downloads_folder) = (&hosted, &downloads);
        let image = std::thread::scope(|scope| {
            let browser = scope.spawn(move || {
                let (hosted, downloads) = (hosted_file, downloads_folder);
                // The browser, as far as the tool can tell: asked to open the page, it puts the file there a little later.
                let Event::OpenPage(address) = events.recv_timeout(std::time::Duration::from_secs(30)).unwrap() else {
                    panic!("the page should be opened first")
                };
                assert_eq!(address, hosted.url);
                std::fs::write(downloads.join(&hosted.name), disc_image("install.wim", &crate::wim::tests::build_wim(xml, 2))).unwrap();
            });
            let image = take_disc(&sink, &job, &mut server);
            browser.join().unwrap();
            image
        })
        .unwrap();
        assert_eq!(image, folder.join("made").join("install.wim"));
        let lines = lines.lock().unwrap();
        assert!(lines.iter().any(|line| line.starts_with("buzzheavier.com only gives files to a browser")), "{lines:?}");
        assert!(lines.iter().any(|line| line.starts_with("SHA-256: ") && line.len() == 9 + 64), "{lines:?}");
        assert!(lines.iter().any(|line| line.trim() == "1: Windows 10 Pro (ARM64, build 19045, 9.8 GB)"), "{lines:?}");
        assert_eq!(server.requests.len(), 1, "only the list was asked for; the file host was left to the browser");
        std::fs::remove_dir_all(folder).unwrap();
    }

    fn image_job(folder: &Path) -> ImageJob {
        ImageJob {
            id: ID.into(),
            language: "en-gb".into(),
            edition: "professional".into(),
            folder: folder.to_path_buf(),
            fast: true,
            stop: Stop::new(),
        }
    }

    fn fetch_scratch(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("woa-deployer-fetch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        folder
    }

    #[test]
    fn a_refusal_by_the_catalog_ends_the_fetch_with_its_reason() {
        let folder = fetch_scratch("refused");
        let (sink, lines, _events) = collector();
        let mut net = Pages::default();
        let question = format!("{CATALOG}/get.php?id={ID}&lang=en-gb&edition=professional");
        net.pages.insert(question.clone(), (400, r#"{"response":{"error":"EMPTY_FILELIST"}}"#.into()));
        let job = image_job(&folder);
        let error = fetch(&sink, &job, &mut net, CATALOG, &Downloader::default()).unwrap_err();
        assert_eq!(error.to_string(), "Microsoft's servers no longer offer this build");
        assert_eq!(net.asked, [question]);
        let lines = lines.lock().unwrap();
        assert!(lines[0].starts_with("Folder: ") && lines[1] == "Asking the catalog which files to get", "{lines:?}");
        assert_eq!(
            fetch_closing(&Fetched::Failed(error.to_string())),
            "error: Microsoft's servers no longer offer this build\n\
             What was downloaded is kept: fetching the same build again continues from there."
        );
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn a_fetch_that_was_asked_to_stop_does_nothing_more() {
        let folder = fetch_scratch("stopped");
        let (sink, _lines, _events) = collector();
        let mut net = Pages::default();
        let job = image_job(&folder);
        job.stop.request();
        let downloader = Downloader { stop: job.stop.clone(), ..Downloader::default() };
        assert!(matches!(fetch(&sink, &job, &mut net, CATALOG, &downloader), Err(uup::Error::Stopped)));
        assert!(net.asked.is_empty() && !folder.exists());
        assert!(fetch_closing(&Fetched::Stopped).starts_with("Stopped. What was downloaded is kept"));
    }

    #[test]
    fn an_image_made_earlier_is_used_without_asking_anyone() {
        let folder = fetch_scratch("earlier");
        std::fs::create_dir_all(&folder).unwrap();
        let layout = Layout::new(&folder);
        let xml = "<WIM><IMAGE INDEX=\"1\"><TOTALBYTES>9800000000</TOTALBYTES><WINDOWS><ARCH>12</ARCH>\
                   <VERSION><BUILD>19041</BUILD></VERSION></WINDOWS><NAME>Windows 10 Pro</NAME></IMAGE></WIM>";
        let (sink, lines, _events) = collector();
        let mut net = Pages::default();

        // Without the recovery environment it is not a finished fetch.
        std::fs::write(layout.image(), crate::wim::tests::build_wim(xml, 2)).unwrap();
        assert!(!made_earlier(&layout));
        std::fs::write(layout.recovery(), "x").unwrap();
        assert!(made_earlier(&layout));

        let image = fetch(&sink, &image_job(&folder), &mut net, CATALOG, &Downloader::default()).unwrap();
        assert_eq!(image, layout.image());
        assert!(net.asked.is_empty(), "nothing was asked of the network");
        let lines = lines.lock().unwrap();
        assert!(lines.iter().any(|line| line.contains("was fetched before")), "{lines:?}");
        assert!(lines.iter().any(|line| line.trim() == "1: Windows 10 Pro (ARM64, build 19041, 9.8 GB)"), "{lines:?}");
        assert_eq!(fetch_closing(&Fetched::Done { image }), "The image is ready: install.wim");

        // Something that is not an image does not count.
        std::fs::write(layout.image(), "not an image").unwrap();
        assert!(!made_earlier(&layout));
        std::fs::remove_dir_all(folder).unwrap();
    }
}
