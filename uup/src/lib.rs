//! Fetches Windows images the way [UUP dump](https://uupdump.net) does.
//!
//! Microsoft does not publish every build of Windows as an image file; for
//! ARM64, Windows 10 never was. What its update servers do hand out is the
//! build in pieces: one file that describes an edition and dozens that hold
//! the file contents. This library gets those pieces and puts them together:
//!
//! 1. [`catalog`] asks which builds exist and which files make one up, and
//!    [`cache`] keeps the answers so that it is asked as seldom as possible.
//! 2. [`download`] brings the files into a folder, from Microsoft's servers,
//!    checking each against its checksum. [`fetch`] does both and copes with
//!    links that expire on the way.
//! 3. `assemble` (on Windows) makes an image file out of them with the
//!    imaging library that ships with Windows.
//!
//! The first two steps need nothing from the operating system. They reach
//! the network through [`transport::Transport`], which the program using the
//! library implements with the HTTP client it already has.

#[cfg(windows)]
pub mod assemble;
pub mod blobs;
pub mod cache;
pub mod catalog;
pub mod download;
pub mod error;
pub mod hash;
pub mod set;
pub mod stop;
pub mod transport;

use std::path::Path;

pub use cache::{Cache, Kept};
pub use catalog::{Build, Catalog, Choice, File, FileSet};
pub use download::Downloader;
pub use error::{Error, Result};
pub use stop::Stop;
pub use transport::{Head, Transport};

/// The file in a download folder that describes the files it holds, so that
/// a download picked up again later need not ask the catalog a second time.
pub const SET_FILE: &str = "uup-set.json";

/// How often new links are asked for when the ones at hand expire.
const REFRESHES: usize = 3;

/// Which files of a build to bring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// What an image of the build as first released is made of.
    Image,
    /// The updates released since as well.
    ImageAndUpdates,
    /// Every file the catalog lists.
    Everything,
}

impl Scope {
    pub fn includes(self, file: &File) -> bool {
        use set::Role;
        matches!(
            (self, set::role(&file.name)),
            (Scope::Everything, _) | (_, Role::Edition | Role::Contents | Role::Package) | (Scope::ImageAndUpdates, Role::Update)
        )
    }
}

/// What [`fetch`] reports while it runs.
#[derive(Debug, Clone, PartialEq)]
pub enum Stage<'a> {
    /// The catalog is being asked which files to get.
    Asking,
    Download(&'a download::Event<'a>),
}

/// Bring the files of a build, in one language and edition, into `folder`.
/// Returns the files that were asked for and are now there.
///
/// Can be stopped and called again: files that are complete are kept and
/// partial ones continued. The catalog is only asked when there is no saved
/// answer in the folder, or when its links have stopped working.
///
/// To be able to end it early, use [`fetch_with`] and a [`Downloader`] that
/// was given a [`Stop`].
pub fn fetch(
    transport: &mut dyn Transport,
    id: &str,
    language: &str,
    edition: &str,
    scope: Scope,
    folder: &Path,
    on_stage: &mut dyn FnMut(&Stage),
) -> Result<FileSet> {
    fetch_with(&Downloader::default(), catalog::UUP_DUMP, transport, id, language, edition, scope, folder, on_stage)
}

/// [`fetch`], with the choices it makes left to the caller.
#[allow(clippy::too_many_arguments)]
pub fn fetch_with(
    downloader: &Downloader,
    endpoint: &str,
    transport: &mut dyn Transport,
    id: &str,
    language: &str,
    edition: &str,
    scope: Scope,
    folder: &Path,
    on_stage: &mut dyn FnMut(&Stage),
) -> Result<FileSet> {
    // A request that makes no sense should not leave a folder behind, and
    // neither should one the catalog has no answer to.
    catalog::check_request(id, language, edition)?;
    let saved = folder.join(SET_FILE);
    let ask = |transport: &mut dyn Transport, on_stage: &mut dyn FnMut(&Stage)| -> Result<FileSet> {
        on_stage(&Stage::Asking);
        let set = Catalog::at(transport, endpoint).files(id, language, edition)?;
        std::fs::create_dir_all(folder).map_err(|e| Error::io(format!("cannot create {}", folder.display()), e))?;
        std::fs::write(&saved, set.to_json()).map_err(|e| Error::io(format!("cannot write {}", saved.display()), e))?;
        Ok(set)
    };
    // A saved answer is good for as long as its links work, and when every
    // file is here already it does not matter that they no longer do.
    let kept = std::fs::read_to_string(&saved).ok().and_then(|text| FileSet::from_json(&text).ok()).filter(|set| {
        set.id.eq_ignore_ascii_case(id.trim())
            && set.language.eq_ignore_ascii_case(language.trim())
            && set.edition.eq_ignore_ascii_case(edition.trim())
    });
    // The saved answer lists every file; what is fetched is the part asked for.
    let chosen = |mut set: FileSet| {
        set.files.retain(|file| scope.includes(file));
        set
    };
    let mut set = chosen(match kept {
        Some(set) => set,
        None => ask(transport, on_stage)?,
    });
    let mut refreshes = 0;
    loop {
        match downloader.download(&set, folder, transport, &mut |event| on_stage(&Stage::Download(event))) {
            Err(Error::Expired) if refreshes < REFRESHES => {
                refreshes += 1;
                set = chosen(ask(transport, on_stage)?);
            }
            result => return result.map(|()| set),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::catalog::tests::{ID, entry, files_answer};
    use crate::transport::testing::FakeTransport;

    const CDN: &str = "http://tlu.dl.delivery.mp.microsoft.com/files";
    const ENDPOINT: &str = "https://catalog.example";

    fn question() -> String {
        format!("{ENDPOINT}/get.php?id={ID}&lang=en-gb&edition=core")
    }

    fn run(net: &mut FakeTransport, folder: &Path) -> (Result<FileSet>, usize) {
        let mut asked = 0;
        let downloader = Downloader { attempts: 2, pause: Duration::ZERO, connections: 1, ..Downloader::default() };
        let result = fetch_with(&downloader, ENDPOINT, net, ID, "en-gb", "core", Scope::Everything, folder, &mut |stage| {
            if *stage == Stage::Asking {
                asked += 1;
            }
        });
        (result, asked)
    }

    #[test]
    fn the_catalog_is_asked_once_and_again_only_when_links_expire() {
        let folder = std::env::temp_dir().join(format!("uup-fetch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let mut net = FakeTransport::default();
        let (a, b) = (b"first file".to_vec(), b"second file, a little longer".to_vec());
        net.page(&format!("{CDN}/a1"), 200, &a);
        net.page(&format!("{CDN}/b1"), 403, b"expired");
        net.page(
            &question(),
            200,
            files_answer(&[entry("a.esd", &a, &format!("{CDN}/a1"), 5), entry("b.esd", &b, &format!("{CDN}/b1"), 9)]).as_bytes(),
        );

        // The link for b has expired and the catalog has nothing newer: give up, keeping a.
        let (result, asked) = run(&mut net, &folder);
        assert!(matches!(result, Err(Error::Expired)));
        assert_eq!(asked, 1 + REFRESHES);
        assert_eq!(std::fs::read(folder.join("a.esd")).unwrap(), a);

        // Now the catalog has a new link. The saved answer is tried first, then the catalog once.
        net.page(&format!("{CDN}/b2"), 200, &b);
        net.page(
            &question(),
            200,
            files_answer(&[entry("a.esd", &a, &format!("{CDN}/a2"), 50), entry("b.esd", &b, &format!("{CDN}/b2"), 90)]).as_bytes(),
        );
        net.requests.clear();
        let (result, asked) = run(&mut net, &folder);
        assert_eq!(result.unwrap().files.len(), 2);
        assert_eq!(asked, 1);
        assert_eq!(
            net.requests.iter().map(|(url, _)| url.as_str()).collect::<Vec<_>>(),
            [format!("{CDN}/b1"), question(), format!("{CDN}/b2")]
        );
        assert_eq!(std::fs::read(folder.join("b.esd")).unwrap(), b);

        // Everything is here: neither the catalog nor Microsoft is contacted.
        net.requests.clear();
        let (result, asked) = run(&mut net, &folder);
        assert!(result.is_ok() && asked == 0 && net.requests.is_empty());

        // Another edition is another question.
        let downloader = Downloader { attempts: 1, pause: Duration::ZERO, connections: 1, ..Downloader::default() };
        let other = fetch_with(&downloader, ENDPOINT, &mut net, ID, "en-gb", "professional", Scope::Image, &folder, &mut |_| {});
        assert!(matches!(other, Err(Error::Network(_))), "the made-up network has no answer for it");
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn only_the_files_asked_for_are_fetched() {
        let folder = std::env::temp_dir().join(format!("uup-fetch-scope-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let mut net = FakeTransport::default();
        let names = [
            "core_en-gb.esd",
            "Microsoft-Windows-Foundation-Package.ESD",
            "OpenSSH-Client-Package-arm64.cab",
            "Windows10.0-KB5136493-arm64.cab",
            "Some.App.msixbundle",
        ];
        let entries: Vec<String> = names
            .iter()
            .map(|name| {
                net.page(&format!("{CDN}/{name}"), 200, name.as_bytes());
                entry(name, name.as_bytes(), &format!("{CDN}/{name}"), 9)
            })
            .collect();
        net.page(&question(), 200, files_answer(&entries).as_bytes());
        let downloader = Downloader { attempts: 1, pause: Duration::ZERO, connections: 1, ..Downloader::default() };
        let mut fetched = |scope: Scope| {
            let set = fetch_with(&downloader, ENDPOINT, &mut net, ID, "en-gb", "core", scope, &folder, &mut |_| {}).unwrap();
            let mut here: Vec<String> =
                std::fs::read_dir(&folder).unwrap().flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).collect();
            here.retain(|name| name != SET_FILE);
            (set.files.len(), here.len())
        };
        assert_eq!(fetched(Scope::Image), (3, 3));
        assert_eq!(fetched(Scope::ImageAndUpdates), (4, 4));
        assert_eq!(fetched(Scope::Everything), (5, 5));
        // The catalog was asked once for all three: its whole answer is kept.
        assert_eq!(net.requests.iter().filter(|(url, _)| *url == question()).count(), 1);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_request_that_makes_no_sense_leaves_nothing_behind() {
        let folder = std::env::temp_dir().join(format!("uup-fetch-nonsense-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let mut net = FakeTransport::default();
        let downloader = Downloader { attempts: 1, pause: Duration::ZERO, connections: 1, ..Downloader::default() };
        for (id, language, edition) in [("abc", "en-gb", "core"), (ID, "en gb", "core"), (ID, "en-gb", "../core")] {
            let result = fetch_with(&downloader, ENDPOINT, &mut net, id, language, edition, Scope::Image, &folder, &mut |_| {});
            assert!(result.is_err(), "{id} {language} {edition}");
        }
        assert!(!folder.exists() && net.requests.is_empty());
    }

    #[test]
    fn the_catalogs_refusal_is_passed_on() {
        let folder = std::env::temp_dir().join(format!("uup-fetch-limited-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let mut net = FakeTransport::default();
        net.page(&question(), 429, br#"{"response":{"error":"USER_RATE_LIMITED"}}"#);
        assert!(matches!(run(&mut net, &folder).0, Err(Error::RateLimited)));
        assert_eq!(net.requests.len(), 1, "a catalog that asks for patience is not asked again at once");
        assert!(!folder.exists(), "and nothing is left behind for an answer that never came");
    }
}
