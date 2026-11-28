//! The catalog: which builds of Windows exist, in which languages and
//! editions, and which files make one up.
//!
//! The answers come from [UUP dump](https://uupdump.net), a service that asks
//! Microsoft's update servers on behalf of its users and publishes what it
//! learns through a small JSON interface. The files themselves are then
//! downloaded from Microsoft, not from UUP dump.
//!
//! The service is run by volunteers and limits how often it may be asked.
//! Nothing here asks it more than once for the same thing, and callers
//! should keep what they are given (see [`FileSet::to_json`]). A caller
//! that is refused for asking too often can wait it out with [`patiently`].

use std::time::Duration;

use serde_json::Value;

use crate::error::{Error, Result};
use crate::stop::Stop;
use crate::transport::{Transport, fetch};

/// The public interface of UUP dump.
pub const UUP_DUMP: &str = "https://api.uupdump.net";

/// An answer from the catalog is a few hundred kilobytes at most.
const ANSWER_LIMIT: usize = 16 * 1024 * 1024;

/// Something Microsoft's update servers offer.
#[derive(Debug, Clone, PartialEq)]
pub struct Build {
    /// What the catalog knows it by.
    pub id: String,
    pub title: String,
    /// The version number, such as `19045.7850`.
    pub build: String,
    /// The processor it is for, such as `arm64`.
    pub arch: String,
    /// When the catalog first saw it, in seconds since 1970.
    pub created: Option<u64>,
}

impl Build {
    /// Whether this is a whole Windows that an image can be made of. The
    /// catalog also lists updates, which only bring an installed Windows
    /// forward.
    pub fn is_complete(&self) -> bool {
        let title = self.title.to_ascii_lowercase();
        !title.starts_with("cumulative update") && !title.starts_with("update for") && !title.contains(".net")
    }
}

/// A language or an edition: the code the catalog uses and a name for people.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub code: String,
    pub name: String,
}

/// One file of a build, with where to get it and how to tell it is right.
#[derive(Debug, Clone, PartialEq)]
pub struct File {
    pub name: String,
    pub size: u64,
    /// Digests of the content in lower-case hexadecimal.
    pub sha1: String,
    pub sha256: Option<String>,
    pub url: String,
    /// When the link stops working, in seconds since 1970.
    pub expires: Option<u64>,
}

/// The files that make up one build in one language and edition.
#[derive(Debug, Clone, PartialEq)]
pub struct FileSet {
    pub id: String,
    pub title: String,
    pub build: String,
    pub arch: String,
    pub language: String,
    pub edition: String,
    pub files: Vec<File>,
}

impl FileSet {
    pub fn total_size(&self) -> u64 {
        self.files.iter().map(|file| file.size).sum()
    }

    /// When the first of the links stops working.
    pub fn expires(&self) -> Option<u64> {
        self.files.iter().filter_map(|file| file.expires).min()
    }

    /// The set as text, for keeping next to the files: a download that is
    /// picked up again later then need not ask the catalog a second time.
    pub fn to_json(&self) -> String {
        let files: Vec<Value> = self
            .files
            .iter()
            .map(|file| {
                serde_json::json!({
                    "name": file.name, "size": file.size, "sha1": file.sha1, "sha256": file.sha256, "url": file.url, "expires": file.expires,
                })
            })
            .collect();
        let set = serde_json::json!({
            "id": self.id, "title": self.title, "build": self.build, "arch": self.arch,
            "language": self.language, "edition": self.edition, "files": files,
        });
        serde_json::to_string_pretty(&set).unwrap_or_default()
    }

    /// Read back what [`FileSet::to_json`] wrote. The content is checked as
    /// strictly as an answer from the catalog.
    pub fn from_json(text: &str) -> Result<FileSet> {
        let bad = || Error::msg("the saved description of the files is damaged");
        let value: Value = serde_json::from_str(text).map_err(|_| bad())?;
        let field = |name: &str| value[name].as_str().map(str::to_string).ok_or_else(bad);
        let mut files = Vec::new();
        for file in value["files"].as_array().ok_or_else(bad)? {
            let text = |name: &str| file[name].as_str().map(str::to_string).ok_or_else(bad);
            files.push(checked(File {
                name: text("name")?,
                size: file["size"].as_u64().ok_or_else(bad)?,
                sha1: text("sha1")?,
                sha256: file["sha256"].as_str().map(str::to_string),
                url: text("url")?,
                expires: file["expires"].as_u64(),
            })?);
        }
        Ok(FileSet {
            id: field("id")?,
            title: field("title")?,
            build: field("build")?,
            arch: field("arch")?,
            language: field("language")?,
            edition: field("edition")?,
            files,
        })
    }
}

/// Whether `text` has the form of a build's identifier.
pub fn is_id(text: &str) -> bool {
    let groups: Vec<&str> = text.split('-').collect();
    groups.iter().map(|group| group.len()).eq([8, 4, 4, 4, 12]) && groups.iter().all(|group| group.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Languages and editions are short words; anything else has no business in an address.
pub(crate) fn is_code(text: &str) -> bool {
    (1..=40).contains(&text.len()) && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// A name that is safe to create in a folder: the catalog's data comes from
/// the network and must not be able to write anywhere else.
fn is_file_name(name: &str) -> bool {
    let reserved = ["CON", "PRN", "AUX", "NUL"];
    let stem = name.split('.').next().unwrap_or_default().to_ascii_uppercase();
    !name.is_empty()
        && name.len() <= 200
        && !name.chars().any(|c| c.is_control() || r#"/\:*?"<>|"#.contains(c))
        && !name.starts_with('.')
        && !name.ends_with(['.', ' '])
        && !reserved.contains(&stem.as_str())
        && !(stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.ends_with(|c: char| c.is_ascii_digit()))
}

fn is_hex(text: &str, length: usize) -> bool {
    text.len() == length && text.chars().all(|c| c.is_ascii_hexdigit())
}

/// Only Microsoft's own download servers are accepted as a source of files.
fn is_microsoft(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://").or_else(|| url.strip_prefix("https://")) else { return false };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit_once(':').map_or(authority, |(host, _)| host).to_ascii_lowercase();
    !authority.contains('@') && ["microsoft.com", "windowsupdate.com"].iter().any(|domain| host.ends_with(&format!(".{domain}")))
}

/// Refuse a file whose description could not be what it claims to be.
fn checked(mut file: File) -> Result<File> {
    file.sha1 = file.sha1.to_ascii_lowercase();
    file.sha256 = file.sha256.map(|digest| digest.to_ascii_lowercase()).filter(|digest| !digest.is_empty());
    let refuse = |why: &str| Err(Error::Catalog(format!("the catalog lists a file this tool will not download: {why}")));
    if !is_file_name(&file.name) {
        return refuse(&format!("'{}' is not a plain file name", file.name.escape_default()));
    }
    if !is_hex(&file.sha1, 40) || file.sha256.as_ref().is_some_and(|digest| !is_hex(digest, 64)) {
        return refuse(&format!("{} has no usable checksum", file.name));
    }
    if !is_microsoft(&file.url) {
        return refuse(&format!("{} is not offered from a Microsoft server", file.name));
    }
    Ok(file)
}

fn encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (byte as char).to_string(),
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// What the catalog's error codes mean.
fn explain(code: &str) -> Error {
    let text = match code {
        "USER_RATE_LIMITED" | "RATE_LIMITED" => return Error::RateLimited,
        "UNSUPPORTED_COMBINATION" => "this build is not offered in that language and edition, or the catalog does not know it",
        "UNSUPPORTED_LANG" => "this build is not offered in that language",
        "UNSUPPORTED_EDITION" => "this build is not offered in that edition",
        "UNSPECIFIED_UPDATE" | "UPDATE_INFORMATION_NOT_EXISTS" | "INCORRECT_ID" => "the catalog does not know this build",
        "EMPTY_FILELIST" | "NO_UPDATE_FOUND" => "Microsoft's servers no longer offer this build",
        "WU_REQUEST_FAILED" => "the catalog could not reach Microsoft's update servers; try again later",
        _ => return Error::Catalog(format!("the catalog answered with an error it calls {code}")),
    };
    Error::Catalog(text.to_string())
}

/// Text fields of an answer, whichever of its usual spellings a number takes.
fn text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.trim().parse().ok())
}

/// A list the service sends either as a list or as a table keyed by position.
fn items(value: &Value) -> Vec<&Value> {
    match value {
        Value::Array(list) => list.iter().collect(),
        Value::Object(table) => table.values().collect(),
        _ => Vec::new(),
    }
}

pub struct Catalog<'a> {
    transport: &'a mut dyn Transport,
    endpoint: String,
}

impl<'a> Catalog<'a> {
    /// The catalog of UUP dump.
    pub fn new(transport: &'a mut dyn Transport) -> Catalog<'a> {
        Catalog::at(transport, UUP_DUMP)
    }

    /// A catalog that speaks the same interface at another address, such as
    /// a copy of UUP dump's software run by someone else.
    pub fn at(transport: &'a mut dyn Transport, endpoint: &str) -> Catalog<'a> {
        Catalog { transport, endpoint: endpoint.trim_end_matches('/').to_string() }
    }

    /// The address this catalog is asked at.
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// Ask one question and return the `response` part of the answer.
    fn ask(&mut self, question: &str) -> Result<Value> {
        let url = format!("{}/{question}", self.endpoint);
        let (head, body) = fetch(self.transport, &url, ANSWER_LIMIT)?;
        // Errors come as JSON too, so look at the body before the status.
        let answer: Option<Value> = serde_json::from_slice(&body).ok();
        if let Some(code) = answer.as_ref().and_then(|answer| answer["response"]["error"].as_str()) {
            return Err(explain(code));
        }
        if head.status == 429 {
            return Err(Error::RateLimited);
        }
        if !(200..300).contains(&head.status) {
            return Err(Error::Status { url, status: head.status });
        }
        match answer {
            Some(mut answer) if answer["response"].is_object() => Ok(answer["response"].take()),
            _ => Err(Error::Catalog("the catalog sent an answer this tool does not understand".to_string())),
        }
    }

    /// The builds whose title, version or processor match `search` (for
    /// example `19045 arm64`), newest first.
    pub fn builds(&mut self, search: &str) -> Result<Vec<Build>> {
        let response = self.ask(&format!("listid.php?search={}&sortByDate=1", encode(search.trim())))?;
        let mut builds: Vec<Build> = items(&response["builds"])
            .into_iter()
            .filter_map(|item| {
                let id = item["uuid"].as_str().filter(|id| is_id(id))?.to_string();
                Some(Build {
                    id,
                    title: text(&item["title"])?,
                    build: text(&item["build"])?,
                    arch: text(&item["arch"])?,
                    created: number(&item["created"]),
                })
            })
            .collect();
        builds.sort_by_key(|build| std::cmp::Reverse(build.created));
        Ok(builds)
    }

    fn choices(&mut self, question: &str, list: &str, names: &str) -> Result<Vec<Choice>> {
        let response = self.ask(question)?;
        Ok(items(&response[list])
            .into_iter()
            .filter_map(Value::as_str)
            .filter(|code| is_code(code))
            .map(|code| Choice { code: code.to_string(), name: response[names][code].as_str().unwrap_or(code).to_string() })
            .collect())
    }

    /// The languages a build is offered in.
    pub fn languages(&mut self, id: &str) -> Result<Vec<Choice>> {
        let id = usable_id(id)?;
        let mut languages = self.choices(&format!("listlangs.php?id={id}"), "langList", "langFancyNames")?;
        languages.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(languages)
    }

    /// The editions a build is offered in for one language.
    pub fn editions(&mut self, id: &str, language: &str) -> Result<Vec<Choice>> {
        let (id, language) = (usable_id(id)?, usable_code(language, "language")?);
        self.choices(&format!("listeditions.php?id={id}&lang={language}"), "editionList", "editionFancyNames")
    }

    /// The files of a build in one language and edition, with fresh links.
    pub fn files(&mut self, id: &str, language: &str, edition: &str) -> Result<FileSet> {
        let (id, language, edition) = (usable_id(id)?, usable_code(language, "language")?, usable_code(edition, "edition")?);
        let response = self.ask(&format!("get.php?id={id}&lang={language}&edition={edition}"))?;
        let table = response["files"].as_object().filter(|table| !table.is_empty());
        let table = table.ok_or_else(|| Error::Catalog("the catalog lists no files for this build".to_string()))?;
        let mut files = Vec::new();
        for (name, entry) in table {
            let missing = || Error::Catalog(format!("the catalog's entry for {} is incomplete", name.escape_default()));
            files.push(checked(File {
                name: name.clone(),
                size: number(&entry["size"]).ok_or_else(missing)?,
                sha1: text(&entry["sha1"]).ok_or_else(missing)?,
                sha256: text(&entry["sha256"]),
                url: text(&entry["url"]).ok_or_else(missing)?,
                expires: number(&entry["expire"]),
            })?);
        }
        files.sort_by_key(|file| file.name.to_ascii_lowercase());
        Ok(FileSet {
            id: id.to_string(),
            title: text(&response["updateName"]).unwrap_or_default(),
            build: text(&response["build"]).unwrap_or_default(),
            arch: text(&response["arch"]).unwrap_or_default(),
            language: language.to_ascii_lowercase(),
            edition: edition.to_ascii_lowercase(),
            files,
        })
    }
}

/// How long to wait before asking again, in seconds, each time the catalog
/// says it is being asked too often. After the last wait it is given up.
const PATIENCE: [u64; 4] = [20, 40, 60, 60];

/// Do something that asks the catalog and, when the catalog answers that it
/// is being asked too often ([`Error::RateLimited`]), wait and do it again,
/// a few times over a few minutes.
///
/// While waiting, `on_wait` is told about once a second how many seconds
/// remain, so that whoever is watching knows why nothing happens. Requesting
/// `stop` ends the wait with [`Error::Stopped`].
pub fn patiently<T>(stop: &Stop, on_wait: &mut dyn FnMut(u64), ask: &mut dyn FnMut() -> Result<T>) -> Result<T> {
    patiently_with(&PATIENCE, &mut || stop.wait(Duration::from_secs(1)), stop, on_wait, ask)
}

fn patiently_with<T>(
    waits: &[u64],
    second: &mut dyn FnMut() -> Result<()>,
    stop: &Stop,
    on_wait: &mut dyn FnMut(u64),
    ask: &mut dyn FnMut() -> Result<T>,
) -> Result<T> {
    let mut waits = waits.iter();
    loop {
        stop.check()?;
        match (ask(), waits.next()) {
            (Err(Error::RateLimited), Some(&seconds)) => {
                for left in (1..=seconds).rev() {
                    on_wait(left);
                    second()?;
                }
            }
            (result, _) => return result,
        }
    }
}

/// Refuse a request that cannot be put to the catalog, before anything is done for it.
pub(crate) fn check_request(id: &str, language: &str, edition: &str) -> Result<()> {
    usable_id(id)?;
    usable_code(language, "language")?;
    usable_code(edition, "edition").map(|_| ())
}

fn usable_id(id: &str) -> Result<&str> {
    let id = id.trim();
    if is_id(id) { Ok(id) } else { Err(Error::msg(format!("'{id}' is not the identifier of a build"))) }
}

fn usable_code<'t>(code: &'t str, what: &str) -> Result<&'t str> {
    let code = code.trim();
    if is_code(code) { Ok(code) } else { Err(Error::msg(format!("'{code}' is not the code of a {what}"))) }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::transport::testing::FakeTransport;

    pub(crate) const ID: &str = "14a71780-0e53-4d34-a7a0-7a5b9eba8d63";

    /// An entry of the file table, shaped like the catalog's.
    pub(crate) fn entry(name: &str, content: &[u8], url: &str, expire: u64) -> String {
        use crate::hash::{Digest, Sha1, Sha256};
        let (mut one, mut two) = (Box::new(Sha1::default()), Box::new(Sha256::default()));
        one.update(content);
        two.update(content);
        format!(
            r#""{name}":{{"sha1":"{}","sha256":"{}","size":"{}","url":"{url}","uuid":"x","expire":{expire},"debug":"x"}}"#,
            one.hex(),
            two.hex().to_ascii_uppercase(),
            content.len()
        )
    }

    pub(crate) fn files_answer(entries: &[String]) -> String {
        format!(
            r#"{{"response":{{"apiVersion":"x","updateName":"Feature update to Windows 10, version 22H2 (19045.7850)","arch":"arm64","build":"19045.7850","sku":4,"files":{{{}}}}},"jsonApiVersion":"0.2.3"}}"#,
            entries.join(",")
        )
    }

    const CDN: &str = "http://tlu.dl.delivery.mp.microsoft.com/filestreamingservice/files";

    #[test]
    fn builds_are_listed_newest_first_and_updates_are_told_apart() {
        let mut net = FakeTransport::default();
        net.page(
            "https://api.uupdump.net/listid.php?search=19045%20arm64&sortByDate=1",
            200,
            br#"{"response":{"apiVersion":"x","builds":{
                "0":{"title":"Cumulative Update for Windows 10 Version 22H2 (19045.7846)","build":"19045.7846","arch":"arm64","created":1794581781,"uuid":"3bb0402e-c62d-44f2-9d59-1f01908546b5"},
                "1":{"title":"Feature update to Windows 10, version 22H2 (19045.7850)","build":"19045.7850","arch":"arm64","created":1794592871,"uuid":"14a71780-0e53-4d34-a7a0-7a5b9eba8d63"},
                "2":{"title":"Not an entry","build":"1","arch":"arm64","uuid":"../../etc"}}},"jsonApiVersion":"0.2.3"}"#,
        );
        let builds = Catalog::new(&mut net).builds(" 19045 arm64 ").unwrap();
        assert_eq!(builds.len(), 2, "an entry without a proper identifier is left out");
        assert_eq!((builds[0].build.as_str(), builds[0].id.as_str(), builds[0].is_complete()), ("19045.7850", ID, true));
        assert!(!builds[1].is_complete());
    }

    #[test]
    fn languages_and_editions_come_with_names() {
        let mut net = FakeTransport::default();
        net.page(
            &format!("https://api.uupdump.net/listlangs.php?id={ID}"),
            200,
            br#"{"response":{"langList":["sv-se","hu-hu","en-gb","bad lang"],"langFancyNames":{"sv-se":"Swedish","hu-hu":"Hungarian","en-gb":"English (United Kingdom)"}}}"#,
        );
        net.page(
            &format!("https://api.uupdump.net/listeditions.php?id={ID}&lang=en-gb"),
            200,
            br#"{"response":{"editionList":["CORE","PROFESSIONAL"],"editionFancyNames":{"CORE":"Windows Home","PROFESSIONAL":"Windows Pro"}}}"#,
        );
        let mut catalog = Catalog::new(&mut net);
        let languages = catalog.languages(ID).unwrap();
        assert_eq!(languages.iter().map(|l| l.code.as_str()).collect::<Vec<_>>(), ["en-gb", "hu-hu", "sv-se"]);
        assert_eq!(languages[1].name, "Hungarian");
        let editions = catalog.editions(ID, "en-gb").unwrap();
        assert_eq!(editions[1], Choice { code: "PROFESSIONAL".into(), name: "Windows Pro".into() });
        // What goes into an address is checked before anything is asked.
        assert!(catalog.languages("14a71780").is_err());
        assert!(catalog.editions(ID, "en-gb&edition=x").is_err());
        assert_eq!(net.requests.len(), 2);
    }

    #[test]
    fn the_files_of_a_build_are_read_and_can_be_kept() {
        let mut net = FakeTransport::default();
        let entries = [
            entry("professional_en-gb.esd", b"metadata", &format!("{CDN}/b?P1=2"), 2000),
            entry("Microsoft-Windows-Foundation-Package.ESD", b"reference", &format!("{CDN}/a?P1=1"), 1000),
        ];
        net.page(
            &format!("https://api.uupdump.net/get.php?id={ID}&lang=en-gb&edition=PROFESSIONAL"),
            200,
            files_answer(&entries).as_bytes(),
        );
        let set = Catalog::new(&mut net).files(ID, "en-gb", "PROFESSIONAL").unwrap();
        assert_eq!((set.build.as_str(), set.arch.as_str(), set.edition.as_str()), ("19045.7850", "arm64", "professional"));
        assert_eq!(
            set.files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
            ["Microsoft-Windows-Foundation-Package.ESD", "professional_en-gb.esd"]
        );
        assert_eq!((set.total_size(), set.expires()), (17, Some(1000)));
        assert_eq!(set.files[0].sha256.as_deref().map(str::len), Some(64));
        assert!(set.files[0].sha256.as_deref().unwrap().chars().all(|c| !c.is_ascii_uppercase()), "digests are compared in lower case");
        assert_eq!(FileSet::from_json(&set.to_json()).unwrap(), set);
        assert!(FileSet::from_json("{}").is_err());
        assert!(FileSet::from_json(&set.to_json().replace("professional_en-gb.esd", r"..\\evil.esd")).is_err());
    }

    #[test]
    fn a_file_that_could_do_harm_is_refused() {
        let good = "http://tlu.dl.delivery.mp.microsoft.com/files/a";
        let cases = [
            (r"..\\..\\Windows\\evil.dll", good, "not a plain file name"),
            ("sub/file.esd", good, "not a plain file name"),
            ("NUL.esd", good, "not a plain file name"),
            ("file.esd", "http://example.org/microsoft.com/a", "not offered from a Microsoft server"),
            ("file.esd", "http://microsoft.com.example.org/a", "not offered from a Microsoft server"),
            ("file.esd", "http://dl.microsoft.com@example.org/a", "not offered from a Microsoft server"),
            ("file.esd", "ftp://dl.microsoft.com/a", "not offered from a Microsoft server"),
        ];
        for (name, url, why) in cases {
            let mut net = FakeTransport::default();
            let question = format!("https://api.uupdump.net/get.php?id={ID}&lang=en-gb&edition=core");
            net.page(&question, 200, files_answer(&[entry(name, b"x", url, 1)]).as_bytes());
            let message = Catalog::new(&mut net).files(ID, "en-gb", "core").unwrap_err().to_string();
            assert!(message.contains(why), "{name} from {url}: {message}");
        }
        assert!(is_microsoft("https://download.windowsupdate.com:443/c/x.cab") && is_file_name("Windows10.0-KB5136493-arm64.cab"));
        assert!(!is_file_name("") && !is_file_name("trailing.") && !is_file_name("com1.cab") && !is_file_name(".hidden"));
    }

    #[test]
    fn the_catalogs_errors_are_explained() {
        let question = format!("https://api.uupdump.net/get.php?id={ID}&lang=en-gb&edition=core");
        let ask = |status: u16, body: &str| {
            let mut net = FakeTransport::default();
            net.page(&question, status, body.as_bytes());
            Catalog::new(&mut net).files(ID, "en-gb", "core").unwrap_err()
        };
        assert!(matches!(ask(429, r#"{"response":{"error":"USER_RATE_LIMITED"},"jsonApiVersion":"0.2.3"}"#), Error::RateLimited));
        assert!(matches!(ask(429, "slow down"), Error::RateLimited));
        assert!(
            ask(400, r#"{"response":{"error":"UNSUPPORTED_COMBINATION"}}"#)
                .to_string()
                .contains("not offered in that language and edition")
        );
        assert!(ask(400, r#"{"response":{"error":"SOMETHING_NEW"}}"#).to_string().contains("SOMETHING_NEW"));
        assert!(matches!(ask(502, "<html>Bad gateway</html>"), Error::Status { status: 502, .. }));
        assert!(ask(200, "<html>hello</html>").to_string().contains("does not understand"));
        assert!(ask(200, r#"{"response":{"files":{}}}"#).to_string().contains("lists no files"));

        let mut net = FakeTransport::default();
        assert!(matches!(Catalog::at(&mut net, "https://catalog.example/").builds("x"), Err(Error::Network(_))));
        assert_eq!(net.requests[0].0, "https://catalog.example/listid.php?search=x&sortByDate=1");
    }

    #[test]
    fn a_catalog_that_asks_for_patience_is_given_it() {
        // Refused twice, then answered: the waits are announced second by second.
        let (mut asked, mut announced, mut seconds) = (0, Vec::new(), 0);
        let stop = Stop::new();
        let mut ask = || {
            asked += 1;
            if asked <= 2 { Err(Error::RateLimited) } else { Ok("answer") }
        };
        let mut second = || {
            seconds += 1;
            Ok(())
        };
        let result = patiently_with(&[3, 2, 9], &mut second, &stop, &mut |left| announced.push(left), &mut ask);
        assert_eq!((result.unwrap(), asked, seconds), ("answer", 3, 5));
        assert_eq!(announced, [3, 2, 1, 2, 1]);

        // Refused every time: it is given up after the last wait, with the refusal.
        let mut asked = 0;
        let result: Result<()> = patiently_with(&[1, 1], &mut || Ok(()), &stop, &mut |_| {}, &mut || {
            asked += 1;
            Err(Error::RateLimited)
        });
        assert!(matches!(result, Err(Error::RateLimited)) && asked == 3);

        // Any other answer, good or bad, is passed on at once.
        let mut asked = 0;
        let result: Result<()> = patiently_with(&[1, 1], &mut || Ok(()), &stop, &mut |_| panic!("no wait"), &mut || {
            asked += 1;
            Err(Error::Catalog("no such build".into()))
        });
        assert!(matches!(result, Err(Error::Catalog(_))) && asked == 1);

        // Asked to stop during a wait: no more questions.
        let (mut asked, waiting) = (0, Stop::new());
        let result: Result<()> = patiently_with(
            &[5],
            &mut || waiting.check(),
            &waiting,
            &mut |left| {
                if left == 3 {
                    waiting.request()
                }
            },
            &mut || {
                asked += 1;
                Err(Error::RateLimited)
            },
        );
        assert!(matches!(result, Err(Error::Stopped)) && asked == 1);
        let result: Result<()> = patiently(&waiting, &mut |_| {}, &mut || panic!("stopped before it began"));
        assert!(matches!(result, Err(Error::Stopped)));
    }
}
