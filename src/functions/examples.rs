//! End-to-end tests: the example scripts, run through the whole pipeline
//! (requirements, checker, interpreter, functions) against simulated disks.

use std::path::{Path, PathBuf};

use crate::archive::tests::build_zip;
use crate::functions::context::testing::{Harness, harness};
use crate::functions::{Builtins, Mode, Runner};
use crate::script::check::check;
use crate::script::{interp, parser, requirements};
use crate::storage::sim::SimStorage;
use crate::storage::{Disk, GptType};

const PHONE: &str = include_str!("../../examples/scripts/phone/Main.txt");
const SD_CARD: &str = include_str!("../../examples/scripts/sdcard/Main.txt");
const DRIVERS: &str = "https://example.org/releases/download/v2/Drivers.v2.zip";

fn settings(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect()
}

/// Check and run a script; returns the harness for inspection.
fn run(source: &str, mode: Mode, base: &Path, disk: Disk, values: &[(&str, &str)]) -> (Harness, crate::error::Result<()>) {
    let script = parser::parse(source).unwrap();
    let required = requirements::parse(source).unwrap();
    assert_eq!(check(&script, &required, &[], &Builtins), [], "the example must pass the checker");
    let (variables, _) = requirements::resolve(&required, &settings(values)).unwrap();

    let releases = format!(
        r#"[{{"tag_name": "v2", "created_at": "2024-01-01T00:00:00Z", "assets": [{{"name": "Drivers.v2.zip", "browser_download_url": "{DRIVERS}"}}]}}]"#
    );
    let drivers = build_zip(&[("touch/touch.inf", b"[Version]"), ("touch/touch.sys", b"MZ")], true);
    let mut h = harness(
        mode,
        base,
        vec![disk],
        vec![("/enum", 1, "The specified entry type is invalid.")],
        vec![("https://api.github.com/repos/example/drivers/releases?per_page=100", releases.into_bytes()), (DRIVERS, drivers)],
    );
    let result = interp::run(&script, variables, &mut Runner { ctx: &mut h.ctx }).map(|_| ());
    (h, result)
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("woa-deployer-example-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn the_sd_card_example_plans_exactly_these_steps() {
    let card = SimStorage::profile("blank:64GB", 5).unwrap();
    let (h, result) = run(SD_CARD, Mode::DryRun, Path::new(r"C:\Scripts"), card, &[("Disk", "5"), ("WimFile", r"D:\install.wim")]);
    result.unwrap();
    assert_eq!(
        h.lines(),
        [
            "echo: Preparing the card",
            "step: erase disk 5 (Simulated blank disk, 64 GB, 0 partition(s)) and create an empty GPT partition table",
            "step: create Basic partition 'SYSTEM' on disk 5: partition 2, 100 MB",
            "step: create Basic partition 'Windows' on disk 5: partition 3, 63.88 GB",
            "step: mount partition 2 'SYSTEM' of disk 5 on D:",
            "step: mount partition 3 'Windows' of disk 5 on E:",
            "step: format partition 2 'SYSTEM' of disk 5 as FAT32 with label 'SYSTEM'",
            "step: format partition 3 'Windows' of disk 5 as NTFS with label 'Windows'",
            "echo: Installing Windows",
            r"step: dism.exe /Apply-Image /ImageFile:D:\install.wim /Index:1 /ApplyDir:E:\",
            r"step: bcdboot.exe E:\Windows /f UEFI /s D: /l en-us",
            r"step: bcdedit.exe /STORE D:\EFI\Microsoft\Boot\BCD /set {default} testsigning on",
            r"step: bcdedit.exe /STORE D:\EFI\Microsoft\Boot\BCD /set {default} nointegritychecks on",
            "step: set the type of partition 2 'SYSTEM' of disk 5 to Esp",
        ]
    );
}

#[test]
fn the_phone_example_makes_room_and_installs() {
    let dir = scratch("phone");
    let image = dir.join("install.wim");
    std::fs::write(&image, "not really an image").unwrap();
    let values = [("Disk", "3"), ("WimFile", image.to_str().unwrap()), ("Size", "20")];
    let (mut h, result) = run(PHONE, Mode::Execute, &dir, SimStorage::phone_disk(3), &values);
    result.unwrap();

    // The disk ends up with Windows next to the shrunken original system.
    let disk = h.ctx.storage.disk(3).unwrap();
    let named = |name: &str| disk.partitions.iter().find(|p| p.name == name).unwrap();
    assert!(named("Data").size.0 < 8_000_000_000, "Data should have given up 20 GB: {}", named("Data").size);
    assert_eq!(named("SYSTEM").type_guid, Some(GptType::Esp.guid()));
    assert_eq!((named("SYSTEM").label(), named("Windows").label()), ("SYSTEM", "Windows"));
    assert!(named("Windows").size.0 > 19_500_000_000, "{}", named("Windows").size);
    assert!(disk.partitions.iter().any(|p| p.name == "MainOS"), "the original system is untouched");

    // The drivers were downloaded and unpacked where DISM is pointed.
    assert!(dir.join("Packages/Drivers/touch/touch.inf").is_file());

    // The tools ran with these command lines, in this order.
    let ran: Vec<String> = h.lines().into_iter().filter_map(|line| line.strip_prefix("run: ").map(str::to_string)).collect();
    let packages = dir.join("Packages").join("Drivers");
    assert_eq!(
        ran,
        [
            format!(r"dism.exe /Apply-Image /ImageFile:{} /Index:1 /ApplyDir:F:\", image.display()),
            r"bcdboot.exe F:\Windows /f UEFI /s E: /l en-us".to_string(),
            r"bcdedit.exe /STORE E:\EFI\Microsoft\Boot\BCD /set {default} testsigning on".to_string(),
            r"bcdedit.exe /STORE E:\EFI\Microsoft\Boot\BCD /set {default} nointegritychecks on".to_string(),
            format!(r"dism.exe /Add-Driver /Image:F:\ /Driver:{} /Recurse", packages.display()),
            r"bcdedit.exe /STORE D:\EFI\Microsoft\Boot\BCD /enum {7619dcca-fafe-11d9-b411-000476eba25f}".to_string(),
            r#"bcdedit.exe /STORE D:\EFI\Microsoft\Boot\BCD /create {7619dcca-fafe-11d9-b411-000476eba25f} /d "Windows on ARM" /application BOOTAPP"#.to_string(),
            r"bcdedit.exe /STORE D:\EFI\Microsoft\Boot\BCD /set {7619dcca-fafe-11d9-b411-000476eba25f} path \EFI\boot\BootShim.efi".to_string(),
            r"bcdedit.exe /STORE D:\EFI\Microsoft\Boot\BCD /default {7619dcca-fafe-11d9-b411-000476eba25f}".to_string(),
        ]
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_phone_example_stops_when_there_is_nothing_to_shrink() {
    let mut disk = SimStorage::phone_disk(3);
    disk.partitions.retain(|p| p.name != "Data");
    disk.size = disk.partitions.iter().map(|p| p.size).fold(crate::size::ByteSize(2 << 20), |a, b| a.checked_add(b).unwrap());
    let (h, result) = run(PHONE, Mode::DryRun, Path::new(r"C:\Scripts"), disk, &[("Disk", "3"), ("WimFile", "x.wim")]);
    let error = result.unwrap_err();
    assert_eq!(error.message(), "Script interrupted: There is no Data partition to take 16GB from");
    // The error points at the Fail call in the script.
    assert_eq!(error.pos().map(|pos| pos.line), Some(42));
    assert!(PHONE.lines().nth(41).unwrap().contains("Fail("));
    assert!(!h.lines().iter().any(|line| line.contains("create")), "nothing may be created after the failure");
}
