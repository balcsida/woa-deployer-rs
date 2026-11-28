//! A list of ready-made installation disc images (`.iso` files) of Windows
//! for ARM64: a second source of Windows images, beside putting one together
//! from the files of Microsoft's update servers.
//!
//! The list is the page <https://massgrave.dev/windows_arm_links>, read from
//! the file that page is made of. It names releases, and for each release
//! one file per language with a link. Where a link leads decides how the
//! file can be had:
//!
//! - Some are on Microsoft's own download server. Those are downloaded as
//!   they are.
//! - The others are kept by file hosts that only give files to a browser:
//!   they check that there is a person at the other end, and this tool does
//!   not pretend to be one. For those the page is opened in the user's
//!   browser, and the tool takes the file once the browser has it (see
//!   [`crate::iso::await_download`]).
//!
//! Only the file hosts the user has said they trust are accepted; a link to
//! anywhere else is left out of the list. For a file that does not come from
//! Microsoft's server there is nothing to prove that it is the file
//! Microsoft made: the list gives no checksums.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use uup::{Error, Result, Stop, Transport};

use crate::iso;

/// The page as people see it.
pub const PAGE: &str = "https://massgrave.dev/windows_arm_links";
/// The file that page is made of.
pub const SOURCE: &str = "https://raw.githubusercontent.com/massgravel/massgrave.dev/main/docs/windows_arm_links.md";
/// The file hosts whose files are accepted, beside Microsoft's own server.
const TRUSTED: [&str; 2] = ["buzzheavier.com", "zerofs.link"];
/// The list is a few dozen kilobytes.
const LIMIT: usize = 4 * 1024 * 1024;

/// How a file can be had.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Host {
    /// It is on Microsoft's own server and can be downloaded as it is.
    Microsoft,
    /// It is kept by this file host, which only gives files to a browser.
    Browser(String),
}

/// One disc image: a release of Windows in one language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsoFile {
    /// The language as the list calls it, such as `English` or `Eng Intl`.
    pub language: String,
    /// The name of the file.
    pub name: String,
    pub url: String,
    pub host: Host,
}

/// A release of Windows that the list has disc images of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// What the list calls it, such as `Windows 10 Business 22H2`.
    pub name: String,
    /// Its version number, such as `19045.5854`, when the list gives one.
    pub build: String,
    /// What the list warns about for this release, if anything.
    pub caution: Option<String>,
    pub files: Vec<IsoFile>,
}

impl Release {
    /// The name with the version number: `Windows 10 Business 22H2 (19045.5854)`.
    pub fn label(&self) -> String {
        if self.build.is_empty() { self.name.clone() } else { format!("{} ({})", self.name, self.build) }
    }
}

/// A list, and how it was come by (compare [`uup::Kept`]).
#[derive(Debug)]
pub struct Listed {
    pub releases: Vec<Release>,
    /// When the list was read from its source, in seconds since 1970.
    pub asked: u64,
    /// Set when a fresh list was wanted and could not be had: why not.
    pub problem: Option<Error>,
}

/// Where a link leads, if it is somewhere files are accepted from.
fn host_of(url: &str) -> Option<Host> {
    let rest = url.strip_prefix("https://")?;
    let host = rest.split(['/', '?', '#']).next()?.to_ascii_lowercase();
    if host.contains(['@', ':']) {
        return None;
    }
    if host == "microsoft.com" || host.ends_with(".microsoft.com") {
        Some(Host::Microsoft)
    } else {
        TRUSTED.iter().find(|trusted| host == **trusted).map(|trusted| Host::Browser(trusted.to_string()))
    }
}

/// A name that is safe to create in a folder and to look for in one: the
/// list comes from the network.
fn is_iso_name(name: &str) -> bool {
    let reserved = ["CON", "PRN", "AUX", "NUL"];
    let stem = name.split('.').next().unwrap_or_default().to_ascii_uppercase();
    (5..=200).contains(&name.len())
        && name.to_ascii_lowercase().ends_with(".iso")
        && !name.chars().any(|c| c.is_control() || r#"/\:*?"<>|"#.contains(c))
        && !name.starts_with(['.', ' '])
        && !reserved.contains(&stem.as_str())
}

/// Text from the list, for showing: without its markup, and not endless.
fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    // A link is shown as its words.
    while let Some(start) = rest.find('[') {
        let (before, link) = rest.split_at(start);
        out.push_str(before);
        match link.find("](").and_then(|middle| link[middle..].find(')').map(|end| (middle, middle + end))) {
            Some((middle, end)) => {
                out.push_str(&link[1..middle]);
                rest = &link[end + 1..];
            }
            None => {
                out.push('[');
                rest = &link[1..];
            }
        }
    }
    out.push_str(rest);
    let out: String = out.replace("**", "").chars().filter(|c| !c.is_control()).collect();
    out.trim().chars().take(400).collect()
}

/// The value of `name="..."` in a tag.
fn attribute<'t>(tag: &'t str, name: &str) -> Option<&'t str> {
    let start = tag.find(&format!("{name}=\""))? + name.len() + 2;
    Some(&tag[start..start + tag[start..].find('"')?])
}

/// Read the list out of the text of its source file.
///
/// The file is a page written for people: each release is a tab with a line
/// giving its version and a table of languages and links. Anything that
/// does not have that form is passed over, as is every link that leads
/// somewhere files are not accepted from.
pub fn parse(text: &str) -> Vec<Release> {
    let mut releases: Vec<Release> = Vec::new();
    let mut current: Option<Release> = None;
    let mut warning = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with("<TabItem") || line.starts_with("</TabItem") {
            releases.extend(current.take());
            warning = false;
            if let Some(name) = attribute(line, "value").map(plain).filter(|name| !name.is_empty() && line.starts_with("<TabItem")) {
                current = Some(Release { name, build: String::new(), caution: None, files: Vec::new() });
            }
            continue;
        }
        let Some(release) = current.as_mut() else { continue };
        if line.starts_with(":::") {
            warning = line.starts_with(":::warning");
        } else if warning {
            // The first sentence of the warning that is more than its heading.
            if release.caution.is_none() && !line.is_empty() && !(line.starts_with("**") && line.ends_with("**")) {
                release.caution = Some(plain(line));
            }
        } else if let Some(build) = line.strip_prefix("Build - ") {
            release.build = build.chars().take_while(|c| c.is_ascii_digit() || *c == '.').take(24).collect();
        } else if line.starts_with('|') {
            let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
            let [language, _architecture, link] = cells.as_slice() else { continue };
            let Some((name, url)) = link.strip_prefix('[').and_then(|link| link.split_once("](")) else { continue };
            let url = url.trim_end_matches(')').trim();
            let language = plain(language);
            if let Some(host) = host_of(url).filter(|_| is_iso_name(name) && !language.is_empty()) {
                release.files.push(IsoFile { language, name: name.to_string(), url: url.to_string(), host });
            }
        }
    }
    releases.extend(current);
    releases.retain(|release| !release.files.is_empty());
    releases
}

fn seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

/// Read the list from `address`, keeping a copy in the file `kept`.
///
/// A copy younger than `fresh` is used as it is. Otherwise the list is read
/// anew; if that cannot be done, the copy is used whatever its age and
/// [`Listed::problem`] says why. Only when there is no copy does the failure
/// come back.
pub fn list(transport: &mut dyn Transport, address: &str, kept: &Path, fresh: Duration) -> Result<Listed> {
    let now = seconds(SystemTime::now());
    let copy = std::fs::read_to_string(kept).ok().and_then(|text| {
        let written = seconds(std::fs::metadata(kept).ok()?.modified().ok()?);
        Some((parse(&text), written)).filter(|(releases, _)| !releases.is_empty())
    });
    if let Some((releases, written)) = copy.clone().filter(|(_, written)| *written <= now && now - written < fresh.as_secs()) {
        return Ok(Listed { releases, asked: written, problem: None });
    }
    match read(transport, address) {
        Ok(text) => {
            let releases = parse(&text);
            if releases.is_empty() {
                return fallen_back(copy, Error::msg(format!("{} no longer has the form this tool can read", without_scheme(address))));
            }
            // Failing to keep the copy is no reason to withhold the list.
            if let Some(folder) = kept.parent().filter(|folder| !folder.as_os_str().is_empty()) {
                let _ = std::fs::create_dir_all(folder);
            }
            let _ = std::fs::write(kept, text);
            Ok(Listed { releases, asked: now, problem: None })
        }
        Err(error) => fallen_back(copy, error),
    }
}

fn fallen_back(copy: Option<(Vec<Release>, u64)>, problem: Error) -> Result<Listed> {
    match copy {
        Some((releases, written)) if !matches!(problem, Error::Stopped) => Ok(Listed { releases, asked: written, problem: Some(problem) }),
        _ => Err(problem),
    }
}

fn without_scheme(address: &str) -> &str {
    address.split_once("://").map_or(address, |(_, rest)| rest)
}

/// Fetch the text at `address`.
fn read(transport: &mut dyn Transport, address: &str) -> Result<String> {
    let mut status = 0;
    let mut body = Vec::new();
    transport.get(
        address,
        0,
        &mut |head| {
            status = head.status;
            Ok(())
        },
        &mut |piece| {
            if body.len() + piece.len() > LIMIT {
                return Err(Error::msg(format!("{} is far longer than a list of files should be", without_scheme(address))));
            }
            body.extend_from_slice(piece);
            Ok(())
        },
    )?;
    if !(200..300).contains(&status) {
        return Err(Error::Status { url: address.to_string(), status });
    }
    String::from_utf8(body).map_err(|_| Error::msg(format!("{} is not text", without_scheme(address))))
}

/// The folder name for what is made of the disc image called `name`.
pub fn folder_name(name: &str) -> String {
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    stem.trim().to_lowercase()
}

/// The disc image to get a Windows image from.
#[derive(Debug, Clone, PartialEq)]
pub enum Disc {
    /// One from the list.
    Listed(IsoFile),
    /// A file the user has.
    File(PathBuf),
}

impl Disc {
    /// The name of the file.
    pub fn name(&self) -> String {
        match self {
            Disc::Listed(file) => file.name.clone(),
            Disc::File(path) => path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default(),
        }
    }
}

/// What [`obtain`] reports while it runs.
#[derive(Debug, Clone, PartialEq)]
pub enum Step<'a> {
    /// The image was taken out of this disc image before; it is used as it is.
    MadeEarlier(&'a Path),
    /// The disc image is being downloaded from Microsoft's server.
    Downloading { done: u64, total: Option<u64> },
    /// The disc image has to be downloaded with a browser, from this page;
    /// it is then looked for in these folders until it has arrived.
    NeedsBrowser { file: &'a IsoFile, host: &'a str, folders: &'a [PathBuf] },
    /// The disc image is here.
    Found(&'a Path),
    /// The checksum of a disc image that did not come from Microsoft's server is being worked out...
    Checking { done: u64, total: u64 },
    /// ...and this is it.
    Checksum(&'a str),
    /// The Windows image is being copied out of the disc image.
    Taking { done: u64, total: u64 },
}

/// The Windows image in `folder`, if one was put there before and is whole.
pub fn made_earlier(folder: &Path) -> Option<PathBuf> {
    // The image gets its name only once it has been copied to the end.
    ["install.wim", "install.esd"]
        .iter()
        .map(|name| folder.join(name))
        .find(|image| crate::wim::images(image).is_ok_and(|images| !images.is_empty()))
}

/// Get the Windows image of `disc` into `folder` and return where it is.
///
/// A disc image from Microsoft's server is downloaded into `folder` (and
/// removed again once the image is out of it). One that only a browser can
/// download is looked for in `look_in`, where browsers put what they
/// download, and waited for there. A file the user has is used where it is,
/// and left alone.
pub fn obtain(
    transport: &mut dyn Transport,
    disc: &Disc,
    folder: &Path,
    look_in: &[PathBuf],
    stop: &Stop,
    on_step: &mut dyn FnMut(&Step),
) -> Result<PathBuf> {
    stop.check()?;
    if let Some(image) = made_earlier(folder) {
        on_step(&Step::MadeEarlier(&image));
        return Ok(image);
    }
    let (file, downloaded) = match disc {
        Disc::File(path) => (path.clone(), false),
        Disc::Listed(file) => match &file.host {
            Host::Microsoft => {
                let target = folder.join(&file.name);
                iso::download(transport, &file.url, &target, stop, &mut |done, total| on_step(&Step::Downloading { done, total }))?;
                (target, true)
            }
            Host::Browser(host) => {
                let found = match iso::find_download(&file.name, look_in) {
                    Some(found) => found,
                    None => {
                        on_step(&Step::NeedsBrowser { file, host, folders: look_in });
                        iso::await_download(&file.name, look_in, stop)?
                    }
                };
                (found, false)
            }
        },
    };
    on_step(&Step::Found(&file));
    if !downloaded {
        // Nothing vouches for this file. Say what it is, so that it can be
        // compared with what Microsoft says its file is.
        let checksum = iso::checksum(&file, stop, &mut |done, total| on_step(&Step::Checking { done, total }))?;
        on_step(&Step::Checksum(&checksum));
    }
    let image = iso::take_image(&file, folder, stop, &mut |done, total| on_step(&Step::Taking { done, total }))?;
    if downloaded {
        // The image is what was wanted; the disc image around it is as large again.
        let _ = std::fs::remove_file(&file);
    }
    Ok(image)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::iso::tests::Server;

    /// A page in the form of the real one, with made-up links.
    pub(crate) const PAGE_TEXT: &str = r#"---
sidebar_label: Windows ARM64
---

# Windows ARM64 Download

## Download Links

### Windows 11

import Tabs from '@theme/Tabs';

<Tabs>

<TabItem value="Windows 11 Consumer 25H2" label="Windows 11 Consumer 25H2 ❤" default>

**Windows 11 Consumer 25H2**

Build - 26200.6584

Official Microsoft **static download links** are provided below. You can also download from [Microsoft](https://www.microsoft.com/en-us/software-download/windows11arm64).

| Language               | Arch | Link   |
|:-----------------------|:-----|:-------|
| Arabic                 | ARM64  | [26200.6584.250915-1905.25h2_ge_release_svc_refresh_CLIENT_CONSUMER_A64FRE_ar-sa.iso](https://software-static.download.prss.microsoft.com/dbazure/888969d5/26200.6584.250915-1905.25h2_ge_release_svc_refresh_CLIENT_CONSUMER_A64FRE_ar-sa.iso) |
| English                | ARM64  | [26200.6584.250915-1905.25h2_ge_release_svc_refresh_CLIENT_CONSUMER_A64FRE_en-us.iso](https://software-static.download.prss.microsoft.com/dbazure/888969d5/26200.6584.250915-1905.25h2_ge_release_svc_refresh_CLIENT_CONSUMER_A64FRE_en-us.iso) |
| Dutch-Netherlands      | ARM64  | Not working, use [Microsoft](https://www.microsoft.com/en-us/software-download/windows11arm64) |

</TabItem>
<TabItem value="Windows 11 Consumer 26H1" label="Windows 11 Consumer 26H1" default>

**Windows 11 Consumer 26H1**

Build - 28000.3501 (November 2026)

:::warning

**Notice for 26H1**

The 26H1 release is intended solely for [certain devices](https://example.org/which). We do **not** recommend installing it.

More words that are not the first.

:::

| Language               | Arch | Link   |
|:-----------------------|:-----|:-------|
| English                | ARM64  | [en-us_windows_11_consumer_editions_version_26h1_arm64_dvd_8af0befe.iso](https://zerofs.link/f/Cgu5ezy/)
| English-United Kingdom | ARM64  | [en-gb_windows_11_consumer_editions_version_26h1_arm64_dvd_8af0befe.iso](https://zerofs.link/f/a5B9BVH/)

</TabItem>

<TabItem value="Old Versions" label="Other Versions" default>

**Other Versions**

Use the [ESD method](https://worproject.com/esd).

</TabItem>
</Tabs>

### Windows 10

<Tabs>

<TabItem value="Windows 10 Business 22H2" label="Windows 10 Business 22H2" default>

**Windows 10 Business 22H2**

Build - 19045.5854

| Language       | Arch  | Link |
|:---------------|:------|:----|
| English        | ARM64 | [SW_DVD9_Win_Pro_10_22H2.31_Arm64_English_Pro_Ent_EDU_N_MLF_X24-05074.iso](https://buzzheavier.com/d7bcpebvol6e) |
| Eng Intl       | ARM64 | [SW_DVD9_Win_Pro_10_22H2.31_Arm64_Eng_Intl_Pro_Ent_EDU_N_MLF_X24-05073.iso](https://buzzheavier.com/s1o2m3e4t5h6) |
| German         | ARM64 | [SW_DVD9_Win_Pro_10_22H2.31_Arm64_German_Pro_Ent_EDU_N_MLF_X24-05078.iso](https://buzzheavier.com/ylugqtrqyvox) |
| Somewhere else | ARM64 | [elsewhere.iso](https://files.example.org/elsewhere.iso) |
| Not a disc     | ARM64 | [setup.exe](https://buzzheavier.com/abcdefabcdef) |
| Up and away    | ARM64 | [..\..\evil.iso](https://buzzheavier.com/abcdefabcdef) |
| Plain          | ARM64 | [plain.iso](http://buzzheavier.com/abcdefabcdef) |
| Disguised      | ARM64 | [disguised.iso](https://buzzheavier.com.example.org/abcdefabcdef) |

</TabItem>
</Tabs>
"#;

    #[test]
    fn the_list_is_read_from_the_page_it_is_written_as() {
        let releases = parse(PAGE_TEXT);
        assert_eq!(
            releases.iter().map(Release::label).collect::<Vec<_>>(),
            ["Windows 11 Consumer 25H2 (26200.6584)", "Windows 11 Consumer 26H1 (28000.3501)", "Windows 10 Business 22H2 (19045.5854)"]
        );
        // A row without a file, and a tab without a table, are passed over.
        assert_eq!(releases[0].files.iter().map(|file| file.language.as_str()).collect::<Vec<_>>(), ["Arabic", "English"]);
        assert_eq!(releases[0].files[1].host, Host::Microsoft);
        assert!(releases[0].files[1].url.ends_with("A64FRE_en-us.iso") && releases[0].caution.is_none());

        assert_eq!(releases[1].files[1].language, "English-United Kingdom");
        assert_eq!(releases[1].files[1].host, Host::Browser("zerofs.link".into()));
        assert_eq!(releases[1].files[1].url, "https://zerofs.link/f/a5B9BVH/");
        assert_eq!(
            releases[1].caution.as_deref(),
            Some("The 26H1 release is intended solely for certain devices. We do not recommend installing it.")
        );

        // Links to anywhere else, files that are not disc images, and names
        // that are not plain names are left out.
        let windows_10 = &releases[2];
        assert_eq!(windows_10.files.iter().map(|file| file.language.as_str()).collect::<Vec<_>>(), ["English", "Eng Intl", "German"]);
        assert_eq!(windows_10.files[0].host, Host::Browser("buzzheavier.com".into()));
        assert_eq!(windows_10.files[0].name, "SW_DVD9_Win_Pro_10_22H2.31_Arm64_English_Pro_Ent_EDU_N_MLF_X24-05074.iso");
        assert_eq!(folder_name(&windows_10.files[0].name), "sw_dvd9_win_pro_10_22h2.31_arm64_english_pro_ent_edu_n_mlf_x24-05074");

        assert!(parse("").is_empty() && parse("# A page about something else\n\n| a | b | c |\n").is_empty());
        assert_eq!(host_of("https://software-static.download.prss.microsoft.com/x.iso"), Some(Host::Microsoft));
        for elsewhere in
            ["https://microsoft.com.example.org/x.iso", "https://example.org/microsoft.com/x.iso", "https://user@zerofs.link/f/x/"]
        {
            assert_eq!(host_of(elsewhere), None, "{elsewhere}");
        }
    }

    #[test]
    fn the_list_is_kept_and_stands_in_when_its_source_cannot_be_read() {
        let folder = std::env::temp_dir().join(format!("woa-deployer-isos-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let kept = folder.join("own").join("isos.md");
        let address = "https://list.example/windows_arm_links.md";
        let day = Duration::from_secs(24 * 3600);
        let mut server = Server::default();

        // No copy and no source: nothing to show.
        assert!(matches!(list(&mut server, address, &kept, day), Err(Error::Status { status: 404, .. })));
        server.files.insert(address.to_string(), PAGE_TEXT.as_bytes().to_vec());
        let first = list(&mut server, address, &kept, day).unwrap();
        assert_eq!((first.releases.len(), first.problem.is_none()), (3, true));
        assert_eq!(server.requests.len(), 2);

        // Within the day the copy answers; when it is too old the source is read again.
        let again = list(&mut server, address, &kept, day).unwrap();
        assert_eq!((again.releases, again.asked, server.requests.len()), (first.releases.clone(), first.asked, 2));
        list(&mut server, address, &kept, Duration::ZERO).unwrap();
        assert_eq!(server.requests.len(), 3);

        // The source is gone, or has become something else: the copy stands in, and says why.
        server.files.clear();
        let old = list(&mut server, address, &kept, Duration::ZERO).unwrap();
        assert!(old.releases == first.releases && matches!(old.problem, Some(Error::Status { status: 404, .. })));
        server.files.insert(address.to_string(), b"<html>A new look for our page</html>".to_vec());
        let old = list(&mut server, address, &kept, Duration::ZERO).unwrap();
        assert!(old.problem.as_ref().is_some_and(|problem| problem.to_string().contains("no longer has the form")), "{:?}", old.problem);
        assert_eq!(parse(&std::fs::read_to_string(&kept).unwrap()).len(), 3, "a page that cannot be read does not replace the copy");
        std::fs::remove_dir_all(folder).unwrap();
    }

    /// A Windows image file with one image in its list and no data.
    fn image_file() -> Vec<u8> {
        let xml = "<WIM><IMAGE INDEX=\"1\"><TOTALBYTES>9800000000</TOTALBYTES><WINDOWS><ARCH>12</ARCH>\
                   <VERSION><BUILD>19045</BUILD></VERSION></WINDOWS><NAME>Windows 10 Pro</NAME></IMAGE></WIM>";
        crate::wim::tests::build_wim(xml, 2)
    }

    fn steps_of(server: &mut Server, disc: &Disc, folder: &Path, look_in: &[PathBuf], stop: &Stop) -> (Result<PathBuf>, Vec<String>) {
        let mut steps = Vec::new();
        let result = obtain(server, disc, folder, look_in, stop, &mut |step| {
            let said = match step {
                Step::MadeEarlier(_) => "made earlier".to_string(),
                Step::Downloading { .. } => "downloading".to_string(),
                Step::NeedsBrowser { host, .. } => format!("needs a browser at {host}"),
                Step::Found(path) => format!("found {}", path.file_name().unwrap().to_string_lossy()),
                Step::Checking { .. } => "checking".to_string(),
                Step::Checksum(sum) => format!("checksum of {} digits", sum.len()),
                Step::Taking { .. } => "taking".to_string(),
            };
            if steps.last() != Some(&said) {
                steps.push(said);
            }
        });
        (result, steps)
    }

    #[test]
    fn a_disc_image_becomes_a_windows_image_whichever_way_it_comes() {
        let folder = std::env::temp_dir().join(format!("woa-deployer-obtain-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let downloads = folder.join("Downloads");
        std::fs::create_dir_all(&downloads).unwrap();
        let look_in = [downloads.clone()];
        let disc_image = crate::iso::tests::disc_image("install.wim", &image_file());
        let releases = parse(PAGE_TEXT);
        let mut server = Server::default();

        // From Microsoft's server: downloaded, taken out, and the disc image is not kept.
        let microsoft = releases[0].files[1].clone();
        server.files.insert(microsoft.url.clone(), disc_image.clone());
        let build = folder.join("from microsoft");
        let (result, steps) = steps_of(&mut server, &Disc::Listed(microsoft.clone()), &build, &look_in, &Stop::new());
        assert_eq!(result.unwrap(), build.join("install.wim"));
        assert_eq!(steps, ["downloading", &format!("found {}", microsoft.name), "taking"]);
        assert_eq!(std::fs::read(build.join("install.wim")).unwrap(), image_file());
        assert!(!build.join(&microsoft.name).exists());
        // Asked for again: it is there already, and nobody is asked.
        server.requests.clear();
        let (result, steps) = steps_of(&mut server, &Disc::Listed(microsoft), &build, &look_in, &Stop::new());
        assert!(result.is_ok() && steps == ["made earlier"] && server.requests.is_empty());

        // From a file host: a browser has to get it. It is waited for, and the wait can be called off.
        let hosted = releases[2].files[0].clone();
        let build = folder.join("from a file host");
        let stop = Stop::new();
        let waiting = std::thread::scope(|scope| {
            let asker = scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(150));
                stop.request();
            });
            let outcome = steps_of(&mut server, &Disc::Listed(hosted.clone()), &build, &look_in, &stop);
            asker.join().unwrap();
            outcome
        });
        assert!(matches!(waiting.0, Err(Error::Stopped)) && waiting.1 == ["needs a browser at buzzheavier.com"], "{:?}", waiting.1);
        assert!(server.requests.is_empty(), "the tool itself asks that host for nothing");
        // Once the browser has put it into the folder for downloads, it is taken from there and left there.
        std::fs::write(downloads.join(&hosted.name), &disc_image).unwrap();
        let (result, steps) = steps_of(&mut server, &Disc::Listed(hosted.clone()), &build, &look_in, &Stop::new());
        assert_eq!(result.unwrap(), build.join("install.wim"));
        assert_eq!(steps, [&format!("found {}", hosted.name)[..], "checking", "checksum of 64 digits", "taking"]);
        assert!(downloads.join(&hosted.name).exists() && server.requests.is_empty());

        // A file the user has: used where it is.
        let own = folder.join("my own.iso");
        std::fs::write(&own, &disc_image).unwrap();
        let build = folder.join("from a file");
        let (result, steps) = steps_of(&mut server, &Disc::File(own.clone()), &build, &look_in, &Stop::new());
        assert!(result.is_ok() && own.exists());
        assert_eq!(steps, ["found my own.iso", "checking", "checksum of 64 digits", "taking"]);
        assert_eq!(Disc::File(own).name(), "my own.iso");
        assert_eq!(made_earlier(&build), Some(build.join("install.wim")));
        assert_eq!(made_earlier(&folder.join("nothing here")), None);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
