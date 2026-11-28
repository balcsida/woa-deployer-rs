//! Keeping the catalog's answers.
//!
//! The catalog limits how often it may be asked, and it is not always there.
//! But what it says about a build does not change, and the list of builds
//! grows slowly. So its answers are worth keeping, in a file, from one run of
//! the program to the next. A [`Cache`] answers from that file when it can,
//! asks the catalog when it must, and when the catalog cannot be asked falls
//! back on what it said before, however long ago, and says so.
//!
//! What is not kept here is the list of a build's files: its download links
//! stop working after a while, and [`crate::fetch`] keeps it next to the
//! files for as long as it is of use.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

use crate::catalog::{Build, Catalog, Choice, is_code, is_id};
use crate::error::{Error, Result};

/// How long the languages and editions of a build are taken as known. They
/// do not change; the limit is there so that a mistake of the catalog's,
/// once it has been put right, does not stay here for ever.
const CHOICES_KEPT: Duration = Duration::from_secs(30 * 24 * 3600);
/// How many searches, and how many builds' languages and editions, are
/// remembered. The ones asked about longest ago are forgotten first.
const SEARCHES: usize = 20;
const BUILDS: usize = 200;

/// Seconds since 1970, by this computer's clock.
pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

/// An answer, and how it was come by.
#[derive(Debug)]
pub struct Kept<T> {
    pub value: T,
    /// When the catalog gave this answer, in seconds since 1970.
    pub asked: u64,
    /// Set when a fresh answer was wanted and could not be had: why the
    /// catalog could not be asked. The answer is then an old one.
    pub problem: Option<Error>,
}

#[derive(Debug, Clone, PartialEq)]
struct Entry<T> {
    asked: u64,
    value: T,
}

/// The catalog's answers, kept in a file.
pub struct Cache {
    path: PathBuf,
    /// The address of the catalog the answers are from.
    catalog: String,
    builds: BTreeMap<String, Entry<Vec<Build>>>,
    languages: BTreeMap<String, Entry<Vec<Choice>>>,
    editions: BTreeMap<String, Entry<Vec<Choice>>>,
    /// The time to go by instead of the clock's, for trying things out.
    pub clock: Option<u64>,
}

/// Searches that differ only in spacing or capitals are the same search.
fn search_key(search: &str) -> String {
    search.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

fn editions_key(id: &str, language: &str) -> String {
    format!("{} {}", id.trim().to_lowercase(), language.trim().to_lowercase())
}

fn choices_to_json(choices: &[Choice]) -> Value {
    choices.iter().map(|choice| json!({ "code": choice.code, "name": choice.name })).collect()
}

/// Read choices back, as strictly as an answer from the catalog: the codes
/// end up in addresses and in folder names.
fn choices_from_json(value: &Value) -> Option<Vec<Choice>> {
    value
        .as_array()?
        .iter()
        .map(|choice| {
            let code = choice["code"].as_str().filter(|code| is_code(code))?;
            Some(Choice { code: code.to_string(), name: choice["name"].as_str().unwrap_or(code).to_string() })
        })
        .collect()
}

fn builds_from_json(value: &Value) -> Option<Vec<Build>> {
    value
        .as_array()?
        .iter()
        .map(|build| {
            Some(Build {
                id: build["id"].as_str().filter(|id| is_id(id))?.to_string(),
                title: build["title"].as_str()?.to_string(),
                build: build["build"].as_str()?.to_string(),
                arch: build["arch"].as_str()?.to_string(),
                created: build["created"].as_u64(),
            })
        })
        .collect()
}

/// The entries of one table of the file. An entry that cannot be read is
/// left out; the catalog is then simply asked again.
fn table<T>(value: &Value, list: &str, read: fn(&Value) -> Option<Vec<T>>) -> BTreeMap<String, Entry<Vec<T>>> {
    let entries = value.as_object().into_iter().flatten();
    entries.filter_map(|(key, entry)| Some((key.clone(), Entry { asked: entry["asked"].as_u64()?, value: read(&entry[list])? }))).collect()
}

/// Forget the entries asked about longest ago until `most` are left.
fn trim<T>(table: &mut BTreeMap<String, Entry<T>>, most: usize) {
    while table.len() > most {
        let Some(oldest) = table.iter().min_by_key(|(_, entry)| entry.asked).map(|(key, _)| key.clone()) else { return };
        table.remove(&oldest);
    }
}

/// Answer from what is kept if it is fresh enough, else by asking; and if
/// asking fails for a reason that may pass, from what is kept after all.
/// The flag says whether the answer is new and has to be kept.
fn answer<T: Clone>(kept: Option<&Entry<T>>, now: u64, fresh: Duration, ask: impl FnOnce() -> Result<T>) -> Result<(Kept<T>, bool)> {
    // An answer from the future means the clock was set back; it says nothing about its age.
    if let Some(entry) = kept.filter(|entry| entry.asked <= now && now - entry.asked <= fresh.as_secs()) {
        return Ok((Kept { value: entry.value.clone(), asked: entry.asked, problem: None }, false));
    }
    match (ask(), kept) {
        (Ok(value), _) => Ok((Kept { value, asked: now, problem: None }, true)),
        (Err(error), Some(entry)) if error.is_temporary() => {
            Ok((Kept { value: entry.value.clone(), asked: entry.asked, problem: Some(error) }, false))
        }
        (Err(error), _) => Err(error),
    }
}

impl Cache {
    /// The answers kept in the file at `path`. A file that is not there, or
    /// that cannot be read, is a cache with nothing in it yet.
    pub fn open(path: &Path) -> Cache {
        let mut cache = Cache {
            path: path.to_path_buf(),
            catalog: String::new(),
            builds: BTreeMap::new(),
            languages: BTreeMap::new(),
            editions: BTreeMap::new(),
            clock: None,
        };
        let read = std::fs::read_to_string(path).ok().and_then(|text| serde_json::from_str::<Value>(&text).ok());
        if let Some(file) = read
            && let Some(catalog) = file["catalog"].as_str()
        {
            cache.catalog = catalog.to_string();
            cache.builds = table(&file["builds"], "builds", builds_from_json);
            cache.languages = table(&file["languages"], "choices", choices_from_json);
            cache.editions = table(&file["editions"], "choices", choices_from_json);
        }
        cache
    }

    fn now(&self) -> u64 {
        self.clock.unwrap_or_else(now)
    }

    /// Answers are only good for the catalog that gave them.
    fn belong_to(&mut self, catalog: &Catalog) {
        if self.catalog != catalog.endpoint() {
            self.catalog = catalog.endpoint().to_string();
            self.builds.clear();
            self.languages.clear();
            self.editions.clear();
        }
    }

    /// Write the file. Failing to is no reason to withhold an answer that
    /// has just been had, so whoever calls this goes on regardless.
    fn save(&self) -> Result<()> {
        let choices = |table: &BTreeMap<String, Entry<Vec<Choice>>>| -> Map<String, Value> {
            table
                .iter()
                .map(|(key, entry)| (key.clone(), json!({ "asked": entry.asked, "choices": choices_to_json(&entry.value) })))
                .collect()
        };
        let builds: Map<String, Value> = self
            .builds
            .iter()
            .map(|(key, entry)| {
                let list: Vec<Value> = entry
                    .value
                    .iter()
                    .map(|build| {
                        json!({
                            "id": build.id, "title": build.title, "build": build.build, "arch": build.arch, "created": build.created,
                        })
                    })
                    .collect();
                (key.clone(), json!({ "asked": entry.asked, "builds": list }))
            })
            .collect();
        let file = json!({
            "catalog": self.catalog, "builds": builds, "languages": choices(&self.languages), "editions": choices(&self.editions),
        });
        let failed = |e| Error::io(format!("cannot write {}", self.path.display()), e);
        if let Some(folder) = self.path.parent().filter(|folder| !folder.as_os_str().is_empty()) {
            std::fs::create_dir_all(folder).map_err(failed)?;
        }
        // Written under another name first, so that a run that is cut off
        // half way does not leave half a file behind.
        let unfinished = self.path.with_extension("part");
        std::fs::write(&unfinished, serde_json::to_string(&file).unwrap_or_default()).map_err(failed)?;
        std::fs::rename(&unfinished, &self.path).map_err(failed)
    }

    /// The builds that match `search`, as [`Catalog::builds`] gives them.
    ///
    /// An answer younger than `fresh` is used as it is. Otherwise the catalog
    /// is asked; if it cannot be reached, or asks for patience, the answer
    /// it gave before is used, whatever its age, and [`Kept::problem`] says
    /// why. Only when there is no such answer does the failure come back.
    pub fn builds(&mut self, catalog: &mut Catalog, search: &str, fresh: Duration) -> Result<Kept<Vec<Build>>> {
        self.belong_to(catalog);
        let key = search_key(search);
        let result = answer(self.builds.get(&key), self.now(), fresh, || catalog.builds(search));
        self.settle(result, key, |cache| &mut cache.builds, SEARCHES)
    }

    /// The languages a build is offered in, as [`Catalog::languages`] gives them.
    pub fn languages(&mut self, catalog: &mut Catalog, id: &str) -> Result<Kept<Vec<Choice>>> {
        self.belong_to(catalog);
        let key = id.trim().to_lowercase();
        let result = answer(self.languages.get(&key), self.now(), CHOICES_KEPT, || catalog.languages(id));
        self.settle(result, key, |cache| &mut cache.languages, BUILDS)
    }

    /// The editions a build is offered in for one language, as [`Catalog::editions`] gives them.
    pub fn editions(&mut self, catalog: &mut Catalog, id: &str, language: &str) -> Result<Kept<Vec<Choice>>> {
        self.belong_to(catalog);
        let key = editions_key(id, language);
        let result = answer(self.editions.get(&key), self.now(), CHOICES_KEPT, || catalog.editions(id, language));
        self.settle(result, key, |cache| &mut cache.editions, BUILDS)
    }

    /// Keep a new answer; forget an old one that the catalog now contradicts.
    fn settle<T: Clone>(
        &mut self,
        result: Result<(Kept<T>, bool)>,
        key: String,
        table: fn(&mut Cache) -> &mut BTreeMap<String, Entry<T>>,
        most: usize,
    ) -> Result<Kept<T>> {
        match result {
            Ok((kept, new)) => {
                if new {
                    table(self).insert(key, Entry { asked: kept.asked, value: kept.value.clone() });
                    trim(table(self), most);
                    let _ = self.save();
                }
                Ok(kept)
            }
            Err(error) => {
                // The catalog was reached and said no: what it said before no longer holds.
                if !error.is_temporary() && !matches!(error, Error::Stopped) && table(self).remove(&key).is_some() {
                    let _ = self.save();
                }
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::tests::ID;
    use crate::transport::testing::FakeTransport;

    const CATALOG: &str = "https://catalog.example";
    const HOUR: Duration = Duration::from_secs(3600);
    const BUILDS_ANSWER: &str = r#"{"response":{"builds":{
        "0":{"title":"Feature update to Windows 10, version 22H2 (19045.7850)","build":"19045.7850","arch":"arm64","created":1794592871,"uuid":"14a71780-0e53-4d34-a7a0-7a5b9eba8d63"},
        "1":{"title":"Cumulative Update for Windows 10 Version 22H2 (19045.7846)","build":"19045.7846","arch":"arm64","created":1794581781,"uuid":"3bb0402e-c62d-44f2-9d59-1f01908546b5"}}}}"#;
    const LANGUAGES_ANSWER: &str =
        r#"{"response":{"langList":["hu-hu","en-gb"],"langFancyNames":{"hu-hu":"Hungarian","en-gb":"English (United Kingdom)"}}}"#;
    const EDITIONS_ANSWER: &str =
        r#"{"response":{"editionList":["CORE","PROFESSIONAL"],"editionFancyNames":{"CORE":"Windows Home","PROFESSIONAL":"Windows Pro"}}}"#;

    fn scratch(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("uup-cache-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        folder.join("kept").join("catalog.json")
    }

    fn builds_question(search: &str) -> String {
        format!("{CATALOG}/listid.php?search={}&sortByDate=1", search.replace(' ', "%20"))
    }

    fn network() -> FakeTransport {
        let mut net = FakeTransport::default();
        net.page(&builds_question("19045 arm64"), 200, BUILDS_ANSWER.as_bytes());
        net.page(&format!("{CATALOG}/listlangs.php?id={ID}"), 200, LANGUAGES_ANSWER.as_bytes());
        net.page(&format!("{CATALOG}/listeditions.php?id={ID}&lang=en-gb"), 200, EDITIONS_ANSWER.as_bytes());
        net
    }

    fn at(path: &Path, time: u64) -> Cache {
        let mut cache = Cache::open(path);
        cache.clock = Some(time);
        cache
    }

    #[test]
    fn an_answer_is_asked_for_once_and_kept_between_runs() {
        let path = scratch("once");
        let mut net = network();
        let start = 1_795_000_000;

        let mut cache = at(&path, start);
        let builds = cache.builds(&mut Catalog::at(&mut net, CATALOG), "19045 arm64", HOUR).unwrap();
        assert_eq!((builds.value.len(), builds.asked, builds.problem.is_none()), (2, start, true));
        let languages = cache.languages(&mut Catalog::at(&mut net, CATALOG), ID).unwrap();
        assert_eq!(languages.value[0].name, "English (United Kingdom)");
        let editions = cache.editions(&mut Catalog::at(&mut net, CATALOG), ID, "en-gb").unwrap();
        assert_eq!(editions.value[1].code, "PROFESSIONAL");
        assert_eq!(net.requests.len(), 3);

        // The same questions again, in the same run and in a later one: nobody is asked.
        for mut cache in [cache, at(&path, start + 1800)] {
            let builds = cache.builds(&mut Catalog::at(&mut net, CATALOG), "  19045   ARM64 ", HOUR).unwrap();
            assert_eq!((builds.value[0].id.as_str(), builds.asked), (ID, start), "it says when the catalog said so");
            assert_eq!(cache.languages(&mut Catalog::at(&mut net, CATALOG), &ID.to_uppercase()).unwrap().value.len(), 2);
            assert_eq!(cache.editions(&mut Catalog::at(&mut net, CATALOG), ID, "EN-GB").unwrap().value.len(), 2);
        }
        assert_eq!(net.requests.len(), 3);

        // The list of builds grows, so it is asked for again once it is old;
        // what a build is offered in is still known weeks later.
        let mut later = at(&path, start + 2 * 24 * 3600);
        assert_eq!(later.builds(&mut Catalog::at(&mut net, CATALOG), "19045 arm64", HOUR).unwrap().asked, start + 2 * 24 * 3600);
        later.languages(&mut Catalog::at(&mut net, CATALOG), ID).unwrap();
        assert_eq!(net.requests.len(), 4);
        // After a month and more, that is asked again too.
        let mut much_later = at(&path, start + 40 * 24 * 3600);
        much_later.languages(&mut Catalog::at(&mut net, CATALOG), ID).unwrap();
        assert_eq!(net.requests.len(), 5);
        // A clock that was set back does not make an answer fresh for ever.
        let mut before = at(&path, start - 5000);
        assert_eq!(before.builds(&mut Catalog::at(&mut net, CATALOG), "19045 arm64", HOUR).unwrap().asked, start - 5000);
        assert_eq!(net.requests.len(), 6);
        std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn a_catalog_that_cannot_be_asked_is_answered_for_from_what_it_said_before() {
        let path = scratch("fallback");
        let mut net = network();
        let start = 1_795_000_000;
        at(&path, start).builds(&mut Catalog::at(&mut net, CATALOG), "19045 arm64", HOUR).unwrap();

        // Days later the catalog is gone, then busy, then asks for patience.
        let question = builds_question("19045 arm64");
        let mut cache = at(&path, start + 3 * 24 * 3600);
        net.pages.remove(&question);
        let old = cache.builds(&mut Catalog::at(&mut net, CATALOG), "19045 arm64", HOUR).unwrap();
        assert_eq!((old.value.len(), old.asked), (2, start));
        assert!(matches!(old.problem, Some(Error::Network(_))));
        net.page(&question, 504, b"<html>Gateway time-out</html>");
        let old = cache.builds(&mut Catalog::at(&mut net, CATALOG), "19045 arm64", HOUR).unwrap();
        assert!(matches!(old.problem, Some(Error::Status { status: 504, .. })) && old.asked == start);
        net.page(&question, 429, br#"{"response":{"error":"USER_RATE_LIMITED"}}"#);
        let old = cache.builds(&mut Catalog::at(&mut net, CATALOG), "19045 arm64", HOUR).unwrap();
        assert!(matches!(old.problem, Some(Error::RateLimited)));

        // What was never asked about cannot be made up.
        assert!(matches!(cache.builds(&mut Catalog::at(&mut net, CATALOG), "26100 arm64", HOUR), Err(Error::Network(_))));
        assert!(matches!(
            cache.languages(&mut Catalog::at(&mut net, CATALOG), "dd0b681a-0acf-4e5d-a628-d638a0f9f4e4"),
            Err(Error::Network(_))
        ));

        // When the catalog is back and says there is no such thing, the old answer goes.
        net.page(&question, 400, br#"{"response":{"error":"NO_UPDATE_FOUND"}}"#);
        assert!(matches!(cache.builds(&mut Catalog::at(&mut net, CATALOG), "19045 arm64", HOUR), Err(Error::Catalog(_))));
        net.pages.remove(&question);
        assert!(matches!(
            at(&path, start + 4 * 24 * 3600).builds(&mut Catalog::at(&mut net, CATALOG), "19045 arm64", HOUR),
            Err(Error::Network(_))
        ));
        std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn what_is_kept_is_read_back_with_care() {
        let path = scratch("care");
        let mut net = network();
        let start = 1_795_000_000;
        let mut cache = at(&path, start);
        cache.builds(&mut Catalog::at(&mut net, CATALOG), "19045 arm64", HOUR).unwrap();
        cache.languages(&mut Catalog::at(&mut net, CATALOG), ID).unwrap();
        net.requests.clear();

        // Another catalog's answers are not this one's.
        let mut other = FakeTransport::default();
        assert!(at(&path, start).builds(&mut Catalog::at(&mut other, "https://other.example"), "19045 arm64", HOUR).is_err());
        assert_eq!(other.requests.len(), 1);

        // A file someone has put something else into: the entry is not believed, and the catalog is asked.
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains(ID) && written.contains(CATALOG) && !path.with_extension("part").exists());
        std::fs::write(&path, written.replace("en-gb", r"..\\..\\elsewhere").replace(ID, "not-an-identifier")).unwrap();
        let mut cache = at(&path, start);
        assert_eq!(cache.builds(&mut Catalog::at(&mut net, CATALOG), "19045 arm64", HOUR).unwrap().value[0].id, ID);
        assert_eq!(cache.languages(&mut Catalog::at(&mut net, CATALOG), ID).unwrap().value[0].code, "en-gb");
        assert_eq!(net.requests.len(), 2);

        // A file that is not one at all is an empty cache, and is replaced.
        std::fs::write(&path, "not json").unwrap();
        let mut cache = at(&path, start);
        cache.languages(&mut Catalog::at(&mut net, CATALOG), ID).unwrap();
        assert_eq!(net.requests.len(), 3);
        assert_eq!(at(&path, start).languages(&mut Catalog::at(&mut net, CATALOG), ID).unwrap().value.len(), 2);
        assert_eq!(net.requests.len(), 3);
        std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn the_oldest_answers_make_room_for_new_ones() {
        let path = scratch("room");
        let mut net = FakeTransport::default();
        let mut cache = at(&path, 1000);
        for number in 0..SEARCHES + 5 {
            let search = format!("search {number}");
            net.page(&builds_question(&search), 200, BUILDS_ANSWER.as_bytes());
            cache.clock = Some(1000 + number as u64);
            cache.builds(&mut Catalog::at(&mut net, CATALOG), &search, HOUR).unwrap();
        }
        let kept = Cache::open(&path);
        assert_eq!(kept.builds.len(), SEARCHES);
        assert!(!kept.builds.contains_key("search 4") && kept.builds.contains_key("search 5") && kept.builds.contains_key("search 24"));
        std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }
}
