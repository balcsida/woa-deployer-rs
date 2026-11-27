//! Functions that download, unpack, copy and show files.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use crate::archive::Archive;
use crate::error::{Error, Result};
use crate::functions::{Args, Context};
use crate::net::decode_component;
use crate::script::value::Value;

// What the two names mean is taken from the current feed, checked against
// the archives its scripts download: `Unzip` keeps an archive's layout, and
// `UnzipRoot` unpacks the contents of its single top-level folder. (The 2021
// version of the original tool had the two the other way round.)

pub(super) fn unzip(ctx: &mut Context, args: &Args) -> Result<Value> {
    unzip_into(ctx, args, false)
}

pub(super) fn unzip_root(ctx: &mut Context, args: &Args) -> Result<Value> {
    unzip_into(ctx, args, true)
}

fn is_url(text: &str) -> bool {
    let lower = text.trim_start().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// Name of the folder an archive unpacks into when the script names none:
/// the last path segment of the URL, or the file name, without its extension.
fn default_folder(source: &str) -> Result<String> {
    let name = if is_url(source) {
        let without_query = source.split(['?', '#']).next().unwrap_or_default();
        let after_scheme = without_query.split_once("://").map_or(without_query, |(_, rest)| rest);
        let path = after_scheme.split_once('/').map_or("", |(_, path)| path);
        decode_component(path.trim_end_matches('/').rsplit('/').next().unwrap_or_default())
    } else {
        source.to_string()
    };
    Path::new(&name)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|stem| !stem.is_empty())
        .ok_or_else(|| Error::msg(format!("cannot tell which folder '{source}' should unpack into; pass a folder name")))
}

fn temp_file(extension: &str) -> PathBuf {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("woa-deployer-{}-{unique}.{extension}", std::process::id()))
}

fn unzip_into(ctx: &mut Context, args: &Args, strip_single_root: bool) -> Result<Value> {
    let source = args.string(0)?;
    let folder = match args.optional_string(2)? {
        Some(folder) => folder,
        None => default_folder(&source)?,
    };
    let target = ctx.path(&args.string(1)?)?.join(folder);
    // What is already unpacked is not fetched again, so a script can be
    // re-run after a failure without repeating its downloads.
    if target.is_dir() {
        ctx.reporter.step(&format!("skip {source}: already unpacked in {}", target.display()));
        return Ok(Value::Unit);
    }
    let verb = if is_url(&source) { "download" } else { "open" };
    ctx.reporter.step(&format!("{verb} {source} and unpack into {}", target.display()));
    if ctx.dry() {
        return Ok(Value::Unit);
    }

    let (archive_path, downloaded) = if is_url(&source) {
        let file = temp_file("zip");
        let reporter = &mut ctx.reporter;
        ctx.net.download(&source, &file, &mut |received, total| {
            reporter.progress(total.filter(|total| *total > 0).map(|total| received as f64 / total as f64));
        })?;
        (file, true)
    } else {
        (ctx.path(&source)?, false)
    };

    // Unpack next to the target and rename, so an interrupted run does not
    // leave a half-filled folder that would be taken for a finished one.
    let partial = target.with_file_name(format!("{}.partial", target.file_name().map(|name| name.to_string_lossy()).unwrap_or_default()));
    let _ = std::fs::remove_dir_all(&partial);
    let reporter = &mut ctx.reporter;
    let result = Archive::open(&archive_path)
        .and_then(|mut archive| {
            archive.unpack(&partial, strip_single_root, &mut |done, total| reporter.progress(Some(done as f64 / total.max(1) as f64)))
        })
        .and_then(|_| std::fs::rename(&partial, &target).map_err(|e| Error::io(format!("cannot create {}", target.display()), e)));
    if downloaded {
        let _ = std::fs::remove_file(&archive_path);
    }
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&partial);
    }
    result.map(|()| Value::Unit)
}

pub(super) fn copy(ctx: &mut Context, args: &Args) -> Result<Value> {
    let source = ctx.path(&args.string(0)?)?;
    let destination_text = args.string(1)?;
    let mut destination = ctx.path(&destination_text)?;
    if destination_text.trim_end().ends_with(['\\', '/']) {
        let name = source.file_name().ok_or_else(|| Error::msg(format!("{} is not a file", source.display())))?;
        destination.push(name);
    }
    ctx.reporter.step(&format!("copy {} to {}", source.display(), destination.display()));
    if !ctx.dry() {
        copy_file(&source, &destination)?;
    }
    Ok(Value::Unit)
}

fn copy_file(source: &Path, destination: &Path) -> Result<()> {
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent).map_err(|e| Error::io(format!("cannot create {}", parent.display()), e))?;
    }
    std::fs::copy(source, destination)
        .map(|_| ())
        .map_err(|e| Error::io(format!("cannot copy {} to {}", source.display(), destination.display()), e))
}

pub(super) fn copy_directory(ctx: &mut Context, args: &Args) -> Result<Value> {
    let (source, destination) = (ctx.path(&args.string(0)?)?, ctx.path(&args.string(1)?)?);
    ctx.reporter.step(&format!("copy folder {} to {}", source.display(), destination.display()));
    if !ctx.dry() {
        copy_tree(&source, &destination)?;
    }
    Ok(Value::Unit)
}

fn is_hidden(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    metadata.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0
}

/// Copy everything in `source` into `destination`, skipping hidden items as
/// the original does.
fn copy_tree(source: &Path, destination: &Path) -> Result<()> {
    let list = |e| Error::io(format!("cannot read {}", source.display()), e);
    std::fs::create_dir_all(destination).map_err(|e| Error::io(format!("cannot create {}", destination.display()), e))?;
    for item in std::fs::read_dir(source).map_err(list)? {
        let item = item.map_err(list)?;
        let metadata = item.metadata().map_err(list)?;
        if is_hidden(&metadata) {
            continue;
        }
        let target = destination.join(item.file_name());
        if metadata.is_dir() {
            copy_tree(&item.path(), &target)?;
        } else {
            copy_file(&item.path(), &target)?;
        }
    }
    Ok(())
}

pub(super) fn remove_directory(ctx: &mut Context, args: &Args) -> Result<Value> {
    let folder = ctx.path(&args.string(0)?)?;
    let resolved = std::path::absolute(&folder).unwrap_or_else(|_| folder.clone());
    let base = std::path::absolute(&ctx.base_dir).unwrap_or_else(|_| ctx.base_dir.clone());
    if resolved.parent().is_none() {
        return Err(Error::msg(format!("refusing to delete {}: it is a whole drive", folder.display())));
    }
    if base.starts_with(&resolved) {
        return Err(Error::msg(format!("refusing to delete {}: it contains the running script", folder.display())));
    }
    if !folder.exists() {
        return Ok(Value::Unit);
    }
    ctx.reporter.step(&format!("delete folder {}", folder.display()));
    if !ctx.dry() {
        std::fs::remove_dir_all(&folder).map_err(|e| Error::io(format!("cannot delete {}", folder.display()), e))?;
    }
    Ok(Value::Unit)
}

pub(super) fn display_markdown(ctx: &mut Context, args: &Args) -> Result<Value> {
    let file = ctx.path(&args.string(0)?)?;
    if ctx.dry() {
        ctx.reporter.step(&format!("show {}", file.display()));
        return Ok(Value::Unit);
    }
    // Showing a document is a courtesy. The original stops the deployment
    // when the file is missing; here that is only worth a warning.
    match std::fs::read(&file) {
        Ok(bytes) => {
            let title = file.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            ctx.reporter.document(&title, String::from_utf8_lossy(&bytes).trim_start_matches('\u{feff}'));
        }
        Err(error) => ctx.reporter.warn(&format!("cannot show {}: {error}", file.display())),
    }
    Ok(Value::Unit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::tests::build_zip;
    use crate::functions::context::testing::{Harness, harness};
    use crate::functions::{Mode, Runner};
    use crate::script::interp::Host;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("woa-deployer-files-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn call(h: &mut Harness, name: &str, args: &[&str]) -> Result<Value> {
        let args = args.iter().map(|a| Value::Str(a.to_string())).collect();
        Runner { ctx: &mut h.ctx }.call(name, args, Default::default())
    }

    const ASSET: &str = "https://example.org/releases/download/v1/Changelog.zip";

    /// An archive with everything inside one top-level folder, like the
    /// packages the feed scripts download.
    fn with_asset(mode: Mode, dir: &Path) -> Harness {
        let zip = build_zip(&[("Loader/", b""), ("Loader/changelog.md", b"# Changes\n"), ("Loader/ARM/a.efi", b"a")], true);
        harness(mode, dir, vec![], vec![], vec![(ASSET, zip)])
    }

    #[test]
    fn folder_names_come_from_the_source() {
        assert_eq!(default_folder(ASSET).unwrap(), "Changelog");
        assert_eq!(default_folder("https://x.org/dl/MSM8994.UEFI.Lumia.950.XL.zip").unwrap(), "MSM8994.UEFI.Lumia.950.XL");
        // Azure DevOps artifact URLs end in a query; the original names the folder "artifacts".
        assert_eq!(
            default_folder("https://dev.azure.com/o/p/_apis/build/builds/174/artifacts?artifactName=UEFI%20Loader&%24format=zip").unwrap(),
            "artifacts"
        );
        assert_eq!(default_folder("https://x.org/My%20Drivers.zip").unwrap(), "My Drivers");
        assert_eq!(default_folder(r"C:\downloads\bundle.zip").unwrap(), "bundle");
        assert!(default_folder("https://x.org/").is_err());
    }

    #[test]
    fn unzip_downloads_once_and_keeps_the_archive_layout() {
        let dir = scratch("unzip");
        let mut h = with_asset(Mode::Execute, &dir);
        call(&mut h, "Unzip", &[ASSET, "Packages"]).unwrap();
        // The folder is named after the download; the archive's own folder stays inside it.
        assert_eq!(std::fs::read_to_string(dir.join("Packages/Changelog/Loader/changelog.md")).unwrap(), "# Changes\n");
        assert!(dir.join("Packages/Changelog/Loader/ARM/a.efi").is_file());
        assert!(!dir.join("Packages/Changelog.partial").exists());

        call(&mut h, "Unzip", &[ASSET, "Packages"]).unwrap();
        let gets = h.lines().iter().filter(|line| line.starts_with("get: ")).count();
        assert_eq!(gets, 1, "the second call must reuse what is already unpacked: {:?}", h.lines());
        assert!(h.lines().last().unwrap().starts_with("step: skip "));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unzip_root_drops_the_top_folder_and_honours_the_folder_name() {
        let dir = scratch("unziproot");
        let mut h = with_asset(Mode::Execute, &dir);
        call(&mut h, "UnzipRoot", &[ASSET, "Packages", "UEFI"]).unwrap();
        assert!(dir.join("Packages/UEFI/changelog.md").is_file());
        assert!(dir.join("Packages/UEFI/ARM/a.efi").is_file());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_download_leaves_nothing_behind() {
        let dir = scratch("failed");
        let mut h = with_asset(Mode::Execute, &dir);
        assert!(call(&mut h, "Unzip", &["https://example.org/missing.zip", "Packages"]).is_err());
        assert!(!dir.join("Packages").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_dry_run_touches_neither_network_nor_disk() {
        let dir = scratch("dry");
        let mut h = with_asset(Mode::DryRun, &dir);
        call(&mut h, "Unzip", &[ASSET, "Packages"]).unwrap();
        call(&mut h, "Copy", &["a.txt", r"E:\EFI\"]).unwrap();
        call(&mut h, "CopyDirectory", &["Content", "E:"]).unwrap();
        call(&mut h, "DisplayMarkdown", &[r"Packages\Changelog\changelog.md"]).unwrap();
        assert_eq!(
            h.lines(),
            [
                format!("step: download {ASSET} and unpack into {}", dir.join("Packages").join("Changelog").display()),
                format!(r"step: copy {} to E:\EFI\a.txt", dir.join("a.txt").display()),
                format!(r"step: copy folder {} to E:\", dir.join("Content").display()),
                format!("step: show {}", dir.join(r"Packages\Changelog\changelog.md").display()),
            ]
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn copying_files_and_folders() {
        let dir = scratch("copy");
        std::fs::create_dir_all(dir.join("src/nested")).unwrap();
        std::fs::write(dir.join("src/one.txt"), "1").unwrap();
        std::fs::write(dir.join("src/nested/two.txt"), "2").unwrap();
        let mut h = harness(Mode::Execute, &dir, vec![], vec![], vec![]);

        call(&mut h, "Copy", &[r"src\one.txt", r"out\renamed.txt"]).unwrap();
        call(&mut h, "Copy", &[r"src\one.txt", "into\\"]).unwrap();
        call(&mut h, "CopyDirectory", &["src", "mirror"]).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("out/renamed.txt")).unwrap(), "1");
        assert_eq!(std::fs::read_to_string(dir.join("into/one.txt")).unwrap(), "1");
        assert_eq!(std::fs::read_to_string(dir.join("mirror/nested/two.txt")).unwrap(), "2");

        call(&mut h, "DisplayMarkdown", &[r"src\one.txt"]).unwrap();
        assert_eq!(h.lines().last().unwrap(), "document: one.txt: 1");
        call(&mut h, "DisplayMarkdown", &["absent.md"]).unwrap();
        assert!(h.lines().last().unwrap().starts_with("warn: cannot show "), "{:?}", h.lines().last());
        assert!(call(&mut h, "Copy", &["absent.txt", "x.txt"]).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn remove_directory_has_limits() {
        let dir = scratch("remove");
        std::fs::create_dir_all(dir.join("scripts")).unwrap();
        std::fs::create_dir_all(dir.join("Feed/Devices")).unwrap();
        let mut h = harness(Mode::Execute, &dir.join("scripts"), vec![], vec![], vec![]);

        call(&mut h, "RemoveDirectory", &[r"..\Feed"]).unwrap();
        assert!(!dir.join("Feed").exists());
        call(&mut h, "RemoveDirectory", &[r"..\Feed"]).unwrap();

        assert!(call(&mut h, "RemoveDirectory", &[".."]).unwrap_err().to_string().contains("contains the running script"));
        assert!(call(&mut h, "RemoveDirectory", &[r"C:\"]).unwrap_err().to_string().contains("whole drive"));
        assert!(dir.join("scripts").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
