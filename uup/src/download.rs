//! Downloading the files of a build into a folder.
//!
//! Several gigabytes come over connections that break, from links that
//! expire. So a download can be stopped and picked up again at any point:
//! a file that is complete is recognised by its checksum and left alone, a
//! file that is partly there is continued from where it stopped, and nothing
//! is given its final name before its checksum has been confirmed.

use std::cell::{Cell, RefCell};
use std::fs::{File as DiskFile, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::catalog::{File, FileSet};
use crate::error::{Error, Result};
use crate::hash::{Digest, Sha1, Sha256};
use crate::stop::Stop;
use crate::transport::Transport;

/// What a download reports while it runs.
#[derive(Debug, Clone, PartialEq)]
pub enum Event<'a> {
    /// A file found in the folder is being compared with its checksum.
    Checking(&'a File),
    /// A file is complete. `fetched` says whether any of it had to be downloaded.
    Complete { file: &'a File, fetched: bool },
    /// Data of `file` has arrived. `done` and `total` count bytes of the whole set.
    Progress { file: &'a File, done: u64, total: u64 },
    /// Something went wrong with `file`; it is being tried again.
    Retrying { file: &'a File, reason: String },
}

pub struct Downloader {
    /// How often one file is tried before giving up.
    pub attempts: u32,
    /// The wait before the second attempt; later ones wait longer.
    pub pause: Duration,
    /// How many files are downloaded at the same time, when the transport
    /// can open that many connections.
    pub connections: usize,
    /// Keep a copy of this to end a download early: it then returns
    /// [`Error::Stopped`], and what has arrived stays for the next time.
    pub stop: Stop,
}

impl Default for Downloader {
    fn default() -> Self {
        Downloader { attempts: 5, pause: Duration::from_secs(2), connections: 6, stop: Stop::new() }
    }
}

/// The digest to check a file with: the stronger one when the catalog has it.
fn digest_of(file: &File) -> (Box<dyn Digest>, &str) {
    match &file.sha256 {
        Some(expected) => (Box::new(Sha256::default()), expected),
        None => (Box::new(Sha1::default()), &file.sha1),
    }
}

/// Feed what is already in `path` to `digest`, up to `length` bytes. A large
/// file takes a while, so `halted` is asked on the way whether to go on.
fn digest_existing(path: &Path, length: u64, digest: &mut dyn Digest, halted: &dyn Fn() -> Result<()>) -> Result<()> {
    let failed = |e| Error::io(format!("cannot read {}", path.display()), e);
    let mut file = DiskFile::open(path).map_err(failed)?.take(length);
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        halted()?;
        let read = file.read(&mut buffer).map_err(failed)?;
        if read == 0 {
            return Ok(());
        }
        digest.update(&buffer[..read]);
    }
}

fn length_of(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().filter(|metadata| metadata.is_file()).map(|metadata| metadata.len())
}

/// What happens to one file while it is brought into place. Unlike an
/// [`Event`] it borrows nothing, so it can be handed from thread to thread.
enum Note {
    Checking,
    Retrying(String),
    /// This many bytes of the file are there now.
    Received(u64),
}

/// Keeps count for the whole set and turns notes about single files into events.
struct Board<'a> {
    files: &'a [&'a File],
    total: u64,
    /// Bytes of files that are complete.
    finished: u64,
    /// Bytes of each file that is on its way.
    arriving: Vec<u64>,
}

impl Board<'_> {
    fn done(&self) -> u64 {
        self.finished + self.arriving.iter().sum::<u64>()
    }

    fn note(&mut self, index: usize, note: Note, on_event: &mut dyn FnMut(&Event)) {
        let file = self.files[index];
        match note {
            Note::Checking => on_event(&Event::Checking(file)),
            Note::Retrying(reason) => on_event(&Event::Retrying { file, reason }),
            Note::Received(bytes) => {
                self.arriving[index] = bytes;
                on_event(&Event::Progress { file, done: self.done(), total: self.total });
            }
        }
    }

    fn complete(&mut self, index: usize, fetched: bool, on_event: &mut dyn FnMut(&Event)) {
        let file = self.files[index];
        self.arriving[index] = 0;
        self.finished += file.size;
        on_event(&Event::Complete { file, fetched });
        on_event(&Event::Progress { file, done: self.done(), total: self.total });
    }
}

impl Downloader {
    /// Make sure every file of `set` is in `folder`, complete and intact.
    ///
    /// Returns [`Error::Expired`] when a link no longer works: ask the
    /// catalog for the set again and call this again; what has arrived stays.
    pub fn download(&self, set: &FileSet, folder: &Path, transport: &mut dyn Transport, on_event: &mut dyn FnMut(&Event)) -> Result<()> {
        std::fs::create_dir_all(folder).map_err(|e| Error::io(format!("cannot create {}", folder.display()), e))?;
        // The links that stop working first are used first.
        let mut order: Vec<&File> = set.files.iter().collect();
        order.sort_by_key(|file| file.expires.unwrap_or(u64::MAX));
        let mut board = Board { files: &order, total: set.total_size(), finished: 0, arriving: vec![0; order.len()] };
        let stop = AtomicBool::new(false);

        let wanted = self.connections.min(order.len());
        let connections: Vec<Box<dyn Transport + Send>> =
            if wanted > 1 { (0..wanted).map_while(|_| transport.fork()).collect() } else { Vec::new() };
        if connections.is_empty() {
            for (index, file) in order.iter().enumerate() {
                let fetched = self.one(file, folder, transport, &stop, &mut |note| board.note(index, note, on_event))?;
                board.complete(index, fetched, on_event);
            }
            return Ok(());
        }
        let mut complete = 0;

        // Each connection takes the next file that nobody has taken yet and
        // tells this thread, which alone talks to the caller, how it goes.
        let next = AtomicUsize::new(0);
        let (sender, receiver) = std::sync::mpsc::channel::<(usize, std::result::Result<bool, Error>, Option<Note>)>();
        let mut failure = None;
        std::thread::scope(|scope| {
            for mut connection in connections {
                let sender = sender.clone();
                let (order, next, stop) = (&order, &next, &stop);
                scope.spawn(move || {
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        if index >= order.len() || self.halted(stop).is_err() {
                            break;
                        }
                        let result = self.one(order[index], folder, connection.as_mut(), stop, &mut |note| {
                            let _ = sender.send((index, Ok(false), Some(note)));
                        });
                        let failed = result.is_err();
                        // The outcome is sent before the others are told to
                        // stop, so that the cause arrives before its effects.
                        let _ = sender.send((index, result, None));
                        if failed {
                            stop.store(true, Ordering::Relaxed);
                            break;
                        }
                    }
                });
            }
            drop(sender);
            for (index, outcome, note) in receiver {
                match (outcome, note) {
                    (_, Some(note)) => board.note(index, note, on_event),
                    (Ok(fetched), None) => {
                        complete += 1;
                        board.complete(index, fetched, on_event);
                    }
                    (Err(error), None) => {
                        failure.get_or_insert(error);
                    }
                }
            }
        });
        match failure {
            Some(error) => Err(error),
            // Nothing failed, yet not everything is here: the connections
            // were between two files when they were asked to stop.
            None if complete < order.len() => Err(Error::Stopped),
            None => Ok(()),
        }
    }

    /// Whether to give up: because the caller asked for the download to end,
    /// or because another file of the set has failed.
    fn halted(&self, failed: &AtomicBool) -> Result<()> {
        self.stop.check()?;
        if failed.load(Ordering::Relaxed) {
            return Err(Error::msg("the download was stopped because another file failed"));
        }
        Ok(())
    }

    /// Bring one file into place, telling `note` how it goes. Gives up when
    /// `stop` is set, which is how one failure ends the downloads beside it,
    /// and when the caller asks for the download to end.
    fn one(
        &self,
        file: &File,
        folder: &Path,
        transport: &mut dyn Transport,
        stop: &AtomicBool,
        note: &mut dyn FnMut(Note),
    ) -> Result<bool> {
        let target = folder.join(&file.name);
        let partial = folder.join(format!("{}.part", file.name));
        let remove = |path: &Path| match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(Error::io(format!("cannot remove {}", path.display()), e)),
            _ => Ok(()),
        };

        self.halted(stop)?;
        // Complete already? Only the checksum can tell; the size is a quick first look.
        if let Some(length) = length_of(&target) {
            if length == file.size {
                note(Note::Checking);
                let (mut digest, expected) = digest_of(file);
                digest_existing(&target, length, digest.as_mut(), &|| self.halted(stop))?;
                if digest.hex() == expected {
                    return Ok(false);
                }
            }
            remove(&target)?;
        }

        let mut last = Error::msg(format!("{} could not be downloaded", file.name));
        for attempt in 1..=self.attempts.max(1) {
            if attempt > 1 {
                note(Note::Retrying(last.to_string()));
                let until = Instant::now() + self.pause * (attempt - 1);
                loop {
                    self.halted(stop)?;
                    let left = until.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        break;
                    }
                    std::thread::sleep(left.min(Duration::from_millis(100)));
                }
            }
            match self.attempt(file, &partial, transport, stop, note) {
                Ok(()) => {
                    std::fs::rename(&partial, &target).map_err(|e| Error::io(format!("cannot create {}", target.display()), e))?;
                    return Ok(true);
                }
                // A damaged file is of no use as a start for the next attempt.
                Err(error @ Error::Corrupt { .. }) => {
                    remove(&partial)?;
                    last = error;
                }
                Err(error) if error.is_temporary() && self.halted(stop).is_ok() => last = error,
                Err(error) => return Err(error),
            }
        }
        Err(last)
    }

    /// One attempt: continue `partial` from where it ends, then check it.
    fn attempt(
        &self,
        file: &File,
        partial: &Path,
        transport: &mut dyn Transport,
        stop: &AtomicBool,
        note: &mut dyn FnMut(Note),
    ) -> Result<()> {
        let failed = |e| Error::io(format!("cannot write {}", partial.display()), e);
        let mut output = OpenOptions::new().create(true).truncate(false).read(true).write(true).open(partial).map_err(failed)?;
        let mut have = output.metadata().map_err(failed)?.len();
        if have > file.size {
            // More than the whole file: not a part of this file.
            output.set_len(0).map_err(failed)?;
            have = 0;
        }
        let (mut digest, expected) = digest_of(file);
        if have > 0 {
            note(Note::Checking);
            digest_existing(partial, have, digest.as_mut(), &|| self.halted(stop))?;
            note(Note::Received(have));
        }

        if have < file.size {
            output.seek(SeekFrom::Start(have)).map_err(failed)?;
            // A server that ignores the request to continue sends the file
            // from its start; then so does this, with what it has discarded.
            let received = Cell::new(have);
            let sink = RefCell::new((&mut output, &mut digest));
            transport.get(
                &file.url,
                have,
                &mut |head| match head.status {
                    206 => Ok(()),
                    200 => {
                        if have > 0 {
                            let mut sink = sink.borrow_mut();
                            sink.0.set_len(0).map_err(failed)?;
                            sink.0.seek(SeekFrom::Start(0)).map_err(failed)?;
                            *sink.1 = digest_of(file).0;
                            received.set(0);
                        }
                        Ok(())
                    }
                    // These links are signed with a time limit, and answer like this once it has passed.
                    401 | 403 | 404 | 410 => Err(Error::Expired),
                    status => Err(Error::Status { url: file.url.clone(), status }),
                },
                &mut |piece| {
                    self.halted(stop)?;
                    let so_far = received.get() + piece.len() as u64;
                    if so_far > file.size {
                        return Err(Error::Corrupt { file: file.name.clone() });
                    }
                    received.set(so_far);
                    let mut sink = sink.borrow_mut();
                    sink.0.write_all(piece).map_err(failed)?;
                    sink.1.update(piece);
                    note(Note::Received(so_far));
                    Ok(())
                },
            )?;
            if received.get() < file.size {
                return Err(Error::Network(format!("the download of {} stopped early", file.name)));
            }
        }
        output.flush().map_err(failed)?;
        drop(output);
        if digest.hex() == expected { Ok(()) } else { Err(Error::Corrupt { file: file.name.clone() }) }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::catalog::Catalog;
    use crate::catalog::tests::{ID, entry, files_answer};
    use crate::transport::testing::FakeTransport;

    const CDN: &str = "http://tlu.dl.delivery.mp.microsoft.com/files";

    fn scratch(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("uup-download-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        folder
    }

    /// Content long enough to arrive in many pieces.
    fn content(seed: u8, length: usize) -> Vec<u8> {
        (0..length).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
    }

    /// A network holding a catalog entry for each file and the files themselves.
    fn network(files: &[(&str, &[u8])]) -> (FakeTransport, FileSet) {
        let mut net = FakeTransport::default();
        let entries: Vec<String> = files
            .iter()
            .enumerate()
            .map(|(index, (name, body))| {
                net.page(&format!("{CDN}/{name}"), 200, body);
                entry(name, body, &format!("{CDN}/{name}"), 1000 - index as u64)
            })
            .collect();
        net.page(&format!("https://api.uupdump.net/get.php?id={ID}&lang=en-gb&edition=core"), 200, files_answer(&entries).as_bytes());
        let set = Catalog::new(&mut net).files(ID, "en-gb", "core").unwrap();
        net.requests.clear();
        (net, set)
    }

    fn quick() -> Downloader {
        Downloader { attempts: 4, pause: Duration::ZERO, connections: 4, ..Downloader::default() }
    }

    fn run(net: &mut FakeTransport, set: &FileSet, folder: &Path) -> (Result<()>, Vec<String>) {
        let mut log = Vec::new();
        let result = quick().download(set, folder, net, &mut |event| match event {
            Event::Checking(file) => log.push(format!("checking {}", file.name)),
            Event::Complete { file, fetched } => log.push(format!("{} {}", if *fetched { "fetched" } else { "kept" }, file.name)),
            Event::Retrying { file, reason } => log.push(format!("retrying {}: {reason}", file.name)),
            Event::Progress { .. } => {}
        });
        (result, log)
    }

    #[test]
    fn files_arrive_whole_and_are_not_fetched_twice() {
        let folder = scratch("plain");
        let (a, b) = (content(1, 500), content(2, 90));
        let (mut net, set) = network(&[("a.esd", &a), ("b.cab", &b)]);

        let mut last_progress = (0, 0);
        quick()
            .download(&set, &folder, &mut net, &mut |event| {
                if let Event::Progress { done, total, .. } = event {
                    assert!(*done >= last_progress.0, "progress never goes back");
                    last_progress = (*done, *total);
                }
            })
            .unwrap();
        assert_eq!(last_progress, (590, 590));
        assert_eq!((std::fs::read(folder.join("a.esd")).unwrap(), std::fs::read(folder.join("b.cab")).unwrap()), (a, b));
        // The link that expires first is used first.
        assert_eq!(net.requests.iter().map(|(url, _)| url.as_str()).collect::<Vec<_>>(), [format!("{CDN}/b.cab"), format!("{CDN}/a.esd")]);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 2, "nothing temporary is left behind");

        net.requests.clear();
        let (result, log) = run(&mut net, &set, &folder);
        result.unwrap();
        assert!(net.requests.is_empty(), "complete files are recognised without the network");
        assert_eq!(log, ["checking b.cab", "kept b.cab", "checking a.esd", "kept a.esd"]);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_broken_connection_is_continued_where_it_stopped() {
        let folder = scratch("resume");
        let a = content(3, 1000);
        let (mut net, set) = network(&[("a.esd", &a)]);
        net.breaks = vec![301, 150];
        let (result, log) = run(&mut net, &set, &folder);
        result.unwrap();
        assert_eq!(std::fs::read(folder.join("a.esd")).unwrap(), a);
        // Pieces are 7 bytes: 301 allows 43 of them (301 bytes), then 150 allows 21 more (147).
        assert_eq!(net.requests.iter().map(|(_, from)| *from).collect::<Vec<_>>(), [0, 301, 448]);
        assert_eq!(log.iter().filter(|line| line.starts_with("retrying a.esd: ")).count(), 2, "{log:?}");
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_download_stopped_earlier_is_picked_up_again() {
        let folder = scratch("later");
        let a = content(4, 800);
        let (mut net, set) = network(&[("a.esd", &a)]);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("a.esd.part"), &a[..600]).unwrap();
        let (result, _) = run(&mut net, &set, &folder);
        result.unwrap();
        assert_eq!(net.requests, [(format!("{CDN}/a.esd"), 600)]);
        assert_eq!(std::fs::read(folder.join("a.esd")).unwrap(), a);

        // A server that does not continue sends everything; that works too.
        std::fs::remove_file(folder.join("a.esd")).unwrap();
        std::fs::write(folder.join("a.esd.part"), &a[..600]).unwrap();
        net.pages.get_mut(&format!("{CDN}/a.esd")).unwrap().ignores_ranges = true;
        let (result, _) = run(&mut net, &set, &folder);
        result.unwrap();
        assert_eq!(std::fs::read(folder.join("a.esd")).unwrap(), a);

        // A part that is not the start of this file is found out by the checksum.
        std::fs::remove_file(folder.join("a.esd")).unwrap();
        std::fs::write(folder.join("a.esd.part"), content(9, 600)).unwrap();
        net.pages.get_mut(&format!("{CDN}/a.esd")).unwrap().ignores_ranges = false;
        let (result, log) = run(&mut net, &set, &folder);
        result.unwrap();
        assert!(log.iter().any(|line| line.contains("does not match its checksum")), "{log:?}");
        assert_eq!(std::fs::read(folder.join("a.esd")).unwrap(), a);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn damage_is_noticed_and_never_kept() {
        let folder = scratch("damage");
        let a = content(5, 400);
        let (mut net, set) = network(&[("a.esd", &a)]);

        // Damaged once on the way: fetched again.
        net.corrupt_next = true;
        let (result, log) = run(&mut net, &set, &folder);
        result.unwrap();
        assert_eq!(net.requests.len(), 2, "{log:?}");
        assert_eq!(std::fs::read(folder.join("a.esd")).unwrap(), a);

        // A complete-looking file with wrong content is replaced.
        let mut wrong = a.clone();
        wrong[10] ^= 0xff;
        std::fs::write(folder.join("a.esd"), &wrong).unwrap();
        let (result, log) = run(&mut net, &set, &folder);
        result.unwrap();
        assert_eq!(log, ["checking a.esd", "fetched a.esd"]);
        assert_eq!(std::fs::read(folder.join("a.esd")).unwrap(), a);

        // A server that keeps sending something else never produces the file.
        std::fs::remove_file(folder.join("a.esd")).unwrap();
        net.pages.get_mut(&format!("{CDN}/a.esd")).unwrap().body = content(6, 400);
        let (result, _) = run(&mut net, &set, &folder);
        assert!(matches!(result, Err(Error::Corrupt { .. })));
        assert!(!folder.join("a.esd").exists() && !folder.join("a.esd.part").exists());
        std::fs::remove_dir_all(folder).unwrap();
    }

    /// A made-up network that several threads can use: each connection is
    /// another handle on the same one.
    struct Shared(std::sync::Arc<std::sync::Mutex<FakeTransport>>);

    impl Transport for Shared {
        fn get(
            &mut self,
            url: &str,
            from: u64,
            head: &mut dyn FnMut(&crate::Head) -> Result<()>,
            data: &mut dyn FnMut(&[u8]) -> Result<()>,
        ) -> Result<()> {
            // Look the page up under the lock, serve it outside: connections run side by side.
            let mut snapshot = FakeTransport::default();
            {
                let mut shared = self.0.lock().unwrap();
                shared.requests.push((url.to_string(), from));
                if let Some(page) = shared.pages.get(url) {
                    snapshot.pages.insert(url.to_string(), page.clone());
                }
            }
            snapshot.get(url, from, head, data)
        }

        fn fork(&self) -> Option<Box<dyn Transport + Send>> {
            Some(Box::new(Shared(self.0.clone())))
        }
    }

    #[test]
    fn several_files_are_downloaded_at_once() {
        let folder = scratch("parallel");
        let bodies: Vec<(String, Vec<u8>)> = (0..12).map(|i| (format!("file{i:02}.esd"), content(i as u8, 2000 + 137 * i))).collect();
        let files: Vec<(&str, &[u8])> = bodies.iter().map(|(name, body)| (name.as_str(), body.as_slice())).collect();
        let (net, set) = network(&files);
        let mut shared = Shared(std::sync::Arc::new(std::sync::Mutex::new(net)));

        let (mut complete, mut last) = (Vec::new(), 0);
        quick()
            .download(&set, &folder, &mut shared, &mut |event| match event {
                Event::Complete { file, fetched } => complete.push((file.name.clone(), *fetched)),
                Event::Progress { done, total, .. } => {
                    assert!(done <= total);
                    last = *done;
                }
                _ => {}
            })
            .unwrap();
        assert_eq!(complete.len(), 12);
        assert!(complete.iter().all(|(_, fetched)| *fetched));
        assert_eq!(last, set.total_size(), "the count ends at the whole set");
        for (name, body) in &bodies {
            assert_eq!(&std::fs::read(folder.join(name)).unwrap(), body, "{name}");
        }
        assert_eq!(shared.0.lock().unwrap().requests.len(), 12, "each file is asked for once");

        // One link has expired: the download ends with that, and what did
        // arrive, whole or in part, is kept for the next try.
        let folder = scratch("parallel-expired");
        shared.0.lock().unwrap().page(&format!("{CDN}/file05.esd"), 403, b"expired");
        let result = quick().download(&set, &folder, &mut shared, &mut |_| {});
        assert!(matches!(result, Err(Error::Expired)), "{result:?}");
        assert!(!folder.join("file05.esd").exists());
        shared.0.lock().unwrap().page(&format!("{CDN}/file05.esd"), 200, &bodies[5].1);
        quick().download(&set, &folder, &mut shared, &mut |_| {}).unwrap();
        for (name, body) in &bodies {
            assert_eq!(&std::fs::read(folder.join(name)).unwrap(), body, "{name}");
        }
        std::fs::remove_dir_all(scratch("parallel")).ok();
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_download_can_be_stopped_and_taken_up_again() {
        let folder = scratch("stopped");
        let (a, b) = (content(11, 4000), content(12, 300));
        let (mut net, set) = network(&[("a.esd", &a), ("b.esd", &b)]);

        // Asked to stop when a third of the set has arrived: b is complete by then, a is not.
        let downloader = quick();
        let stop = downloader.stop.clone();
        let result = downloader.download(&set, &folder, &mut net, &mut |event| {
            if matches!(event, Event::Progress { done, .. } if *done >= 1400) {
                stop.request();
            }
        });
        assert!(matches!(result, Err(Error::Stopped)), "{result:?}");
        assert_eq!(std::fs::read(folder.join("b.esd")).unwrap(), b);
        let part = std::fs::read(folder.join("a.esd.part")).unwrap();
        assert!(!folder.join("a.esd").exists() && (1000..2000).contains(&part.len()) && a.starts_with(&part), "{}", part.len());
        assert_eq!(net.requests.len(), 2, "what was stopped on purpose is not tried again");

        // Nothing at all is started once it has been asked to stop.
        net.requests.clear();
        assert!(matches!(downloader.download(&set, &folder, &mut net, &mut |_| {}), Err(Error::Stopped)));
        assert!(net.requests.is_empty());

        // The next download continues a from where it was.
        let (result, _) = run(&mut net, &set, &folder);
        result.unwrap();
        assert_eq!(net.requests, [(format!("{CDN}/a.esd"), part.len() as u64)]);
        assert_eq!(std::fs::read(folder.join("a.esd")).unwrap(), a);

        // Several connections all end when asked, and say so.
        let folder_many = scratch("stopped-many");
        let bodies: Vec<(String, Vec<u8>)> = (0..8).map(|i| (format!("file{i}.esd"), content(i as u8, 3000))).collect();
        let files: Vec<(&str, &[u8])> = bodies.iter().map(|(name, body)| (name.as_str(), body.as_slice())).collect();
        let (net, set) = network(&files);
        let mut shared = Shared(std::sync::Arc::new(std::sync::Mutex::new(net)));
        let downloader = quick();
        let stop = downloader.stop.clone();
        let result = downloader.download(&set, &folder_many, &mut shared, &mut |event| {
            if matches!(event, Event::Progress { done, .. } if *done >= 2000) {
                stop.request();
            }
        });
        assert!(matches!(result, Err(Error::Stopped)), "{result:?}");
        quick().download(&set, &folder_many, &mut shared, &mut |_| {}).unwrap();
        for (name, body) in &bodies {
            assert_eq!(&std::fs::read(folder_many.join(name)).unwrap(), body, "{name}");
        }
        std::fs::remove_dir_all(folder).unwrap();
        std::fs::remove_dir_all(folder_many).unwrap();
    }

    #[test]
    fn expired_links_and_refusals_are_told_apart() {
        let folder = scratch("expired");
        let (a, b) = (content(7, 100), content(8, 100));
        let (mut net, set) = network(&[("a.esd", &a), ("b.esd", &b)]);
        net.page(&format!("{CDN}/a.esd"), 403, b"expired");
        let (result, log) = run(&mut net, &set, &folder);
        assert!(matches!(result, Err(Error::Expired)), "{log:?}");
        // b expires first, so it was fetched before a failed, and it stays.
        assert_eq!(std::fs::read(folder.join("b.esd")).unwrap(), b);
        assert_eq!(net.requests.len(), 2, "an expired link is not tried again");

        net.page(&format!("{CDN}/a.esd"), 503, b"busy");
        net.requests.clear();
        let (result, _) = run(&mut net, &set, &folder);
        assert!(matches!(result, Err(Error::Status { status: 503, .. })));
        assert_eq!(net.requests.len(), 4, "a busy server is tried as often as allowed");

        net.pages.remove(&format!("{CDN}/a.esd"));
        assert!(matches!(run(&mut net, &set, &folder).0, Err(Error::Network(_))));
        std::fs::remove_dir_all(folder).unwrap();
    }
}
