//! Exercises the real disk backend. **It erases the disk it is pointed at.**
//!
//! Run it only through `tests/real_disk.ps1`, which creates a virtual disk
//! for the purpose and removes it afterwards. The test does nothing unless
//! `WOA_DEPLOYER_TEST_DISK` and `WOA_DEPLOYER_TEST_DISK_SIZE` are set, and it
//! refuses a disk that is not a virtual disk of exactly that size.

use std::io::Read;

use woa_deployer::size::ByteSize;
use woa_deployer::storage::windows::{WinStorage, volume_report};
use woa_deployer::storage::{Disk, FileSystem, GptType, PartitionStyle, Storage, type_name};

const MIB: u64 = 1 << 20;

fn target() -> Option<(u32, u64)> {
    let number = std::env::var("WOA_DEPLOYER_TEST_DISK").ok()?.parse().ok()?;
    let size = std::env::var("WOA_DEPLOYER_TEST_DISK_SIZE").ok()?.parse().ok()?;
    Some((number, size))
}

fn show(title: &str, disk: &Disk) {
    println!("\n== {title}: disk {} '{}' {} {}", disk.number, disk.friendly_name, disk.size, disk.style.name());
    for p in &disk.partitions {
        let volume = p.volume.as_ref();
        println!(
            "   {:>2} {:<30} {:<20} offset {:>12} size {:>12} fs {:<6} label {:<10} {}",
            p.number,
            p.name,
            p.type_guid.map(type_name).unwrap_or_default(),
            p.offset,
            p.size.0,
            volume.map(|v| v.file_system.as_str()).unwrap_or("-"),
            volume.map(|v| v.label.as_str()).unwrap_or("-"),
            p.root().unwrap_or_default()
        );
    }
}

fn sector(disk: u32, offset: u64) -> [u8; 512] {
    use std::io::{Seek, SeekFrom};
    let mut device = std::fs::File::open(format!(r"\\.\PhysicalDrive{disk}")).expect("open the disk for reading");
    device.seek(SeekFrom::Start(offset)).unwrap();
    let mut buffer = [0u8; 512];
    device.read_exact(&mut buffer).unwrap();
    buffer
}

#[test]
#[ignore = "erases a disk; run it through tests/real_disk.ps1"]
fn the_backend_changes_a_virtual_disk_as_asked() {
    let (number, expected_size) = target().expect("WOA_DEPLOYER_TEST_DISK and WOA_DEPLOYER_TEST_DISK_SIZE must be set");
    let mut storage = WinStorage::for_disk(number);
    let named = |disk: &Disk, name: &str| disk.partitions.iter().find(|p| p.name == name).cloned();

    // Refuse anything that is not the virtual disk the wrapper made.
    let disk = storage.disk(number).unwrap();
    show("before", &disk);
    assert!(disk.friendly_name.contains("Virtual Disk"), "disk {number} is '{}', not a virtual disk", disk.friendly_name);
    assert_eq!(disk.size.0, expected_size, "disk {number} is not the size of the test disk");
    assert!(!disk.is_system, "disk {number} holds the running Windows");
    assert_ne!(number, 0);

    // --- wipe and initialise ------------------------------------------------
    storage.clear(number, PartitionStyle::Gpt).unwrap();
    let disk = storage.disk(number).unwrap();
    show("after clear(GPT)", &disk);
    assert_eq!(disk.style, PartitionStyle::Gpt);
    assert!(disk.partitions.iter().all(|p| p.type_guid == Some(GptType::Reserved.guid())), "only a reserved partition may remain");
    let reserved = disk.partitions.len();

    // --- create --------------------------------------------------------------
    let system = storage.create_partition(number, GptType::Basic, "SYSTEM", Some(ByteSize::from_mb(100))).unwrap();
    let data = storage.create_partition(number, GptType::Basic, "Data", Some(ByteSize(1500 * MIB))).unwrap();
    let scratch = storage.create_partition(number, GptType::Basic, "Scratch", None).unwrap();
    let disk = storage.disk(number).unwrap();
    show("after creating SYSTEM, Data, Scratch", &disk);
    assert_eq!(disk.partitions.len(), reserved + 3);
    assert_eq!((system.name.as_str(), system.size.0, system.offset % MIB), ("SYSTEM", 100_000_256, 0));
    assert_eq!((data.name.as_str(), data.size.0, data.offset % MIB), ("Data", 1500 * MIB, 0));
    assert_eq!(system.type_guid, Some(GptType::Basic.guid()));
    assert!(system.offset < data.offset && data.offset < scratch.offset, "partitions are placed in order");
    assert!(scratch.size.0 > 6000 * MIB, "the unsized partition takes the rest: {}", scratch.size);
    assert!(disk.available().0 < 8 * MIB, "almost nothing is left free: {}", disk.available());

    // --- mount and format ------------------------------------------------------
    let system_letter = storage.assign_letter(number, system.number).unwrap();
    assert_eq!(storage.assign_letter(number, system.number).unwrap(), system_letter, "mounting twice keeps the letter");
    storage.format(number, system.number, FileSystem::Fat32, "SYSTEM").unwrap();
    storage.format(number, data.number, FileSystem::Ntfs, "Data").unwrap();
    let data_letter = storage.assign_letter(number, data.number).unwrap();
    let disk = storage.disk(number).unwrap();
    show("after formatting SYSTEM and Data", &disk);
    let volume = |disk: &Disk, name: &str| named(disk, name).unwrap().volume.unwrap();
    assert_eq!((volume(&disk, "SYSTEM").file_system.as_str(), volume(&disk, "SYSTEM").label.as_str()), ("FAT32", "SYSTEM"));
    assert_eq!((volume(&disk, "Data").file_system.as_str(), volume(&disk, "Data").label.as_str()), ("NTFS", "Data"));
    assert_ne!(system_letter, data_letter);

    let system_file = format!(r"{system_letter}:\EFI\Boot\hello.txt");
    let data_file = format!(r"{data_letter}:\payload.bin");
    std::fs::create_dir_all(format!(r"{system_letter}:\EFI\Boot")).unwrap();
    std::fs::write(&system_file, "hello from the test").unwrap();
    let payload: Vec<u8> = (0..4 * MIB).map(|n| (n % 251) as u8).collect();
    std::fs::write(&data_file, &payload).unwrap();

    // A label FAT32 cannot hold is refused before anything is formatted.
    assert!(storage.format(number, system.number, FileSystem::Fat32, "THIS LABEL IS FAR TOO LONG").is_err());
    assert_eq!(std::fs::read_to_string(&system_file).unwrap(), "hello from the test", "a refused format changes nothing");

    // A diskpart command that cannot work must come back as an error. The
    // reserved partition has no volume, so it cannot be given a letter.
    if let Some(msr) = disk.partitions.iter().find(|p| p.type_guid == Some(GptType::Reserved.guid())) {
        let failed = storage.assign_letter(number, msr.number);
        println!("\nmounting the reserved partition: {failed:?}");
        assert!(failed.is_err(), "a failing diskpart command must be an error");
    }

    // --- rewrite the table around live volumes ----------------------------------
    storage.remove_partition(number, scratch.number).unwrap();
    assert!(named(&storage.disk(number).unwrap(), "Scratch").is_none());
    let windows = storage.create_partition(number, GptType::Basic, "Windows", Some(ByteSize(2000 * MIB))).unwrap();
    let msr = storage.create_partition(number, GptType::Reserved, "MSR", Some(ByteSize::from_mb(16))).unwrap();
    show("after replacing Scratch with Windows and MSR", &storage.disk(number).unwrap());
    assert_eq!(windows.offset, scratch.offset, "the freed space is reused from its start");
    assert_eq!(msr.type_guid, Some(GptType::Reserved.guid()));
    assert_eq!(std::fs::read_to_string(&system_file).unwrap(), "hello from the test", "SYSTEM survives the table rewrite");
    assert_eq!(std::fs::read(&data_file).unwrap(), payload, "Data survives the table rewrite");

    // --- an EFI system partition from the start, as the phone scripts create it -----
    let esp = storage.create_partition(number, GptType::Esp, "ESPTEST", Some(ByteSize::from_mb(100))).unwrap();
    assert_eq!(esp.type_guid, Some(GptType::Esp.guid()));
    let report = |title: &str| {
        println!(
            "
-- volumes on disk {number}, {title}"
        );
        for line in volume_report().iter().filter(|line| line.contains(&format!("disk {number} "))) {
            println!("   {line}");
        }
    };
    report("before mounting the new EFI system partition");
    let esp_letter = match storage.assign_letter(number, esp.number) {
        Ok(letter) => letter,
        Err(error) => {
            report("after the failed attempt");
            panic!("mounting the EFI system partition: {error}");
        }
    };
    report("after mounting it");
    storage.format(number, esp.number, FileSystem::Fat32, "ESPTEST").unwrap();
    show("after creating, mounting and formatting an EFI system partition", &storage.disk(number).unwrap());
    let esp_file = format!(r"{esp_letter}:\EFI\Boot\BootShim.efi");
    std::fs::create_dir_all(format!(r"{esp_letter}:\EFI\Boot")).unwrap();
    std::fs::write(&esp_file, "not really a loader").unwrap();
    assert_eq!(std::fs::read_to_string(&esp_file).unwrap(), "not really a loader");
    let formatted = named(&storage.disk(number).unwrap(), "ESPTEST").unwrap();
    assert_eq!(formatted.type_guid, Some(GptType::Esp.guid()), "formatting keeps the partition type");
    storage.remove_letter(number, esp.number).unwrap();
    storage.remove_partition(number, esp.number).unwrap();
    assert!(named(&storage.disk(number).unwrap(), "ESPTEST").is_none());

    // --- shrink ----------------------------------------------------------------
    storage.resize_partition(number, data.number, ByteSize(1100 * MIB)).unwrap();
    let disk = storage.disk(number).unwrap();
    show("after shrinking Data to 1100 MiB", &disk);
    let shrunk = named(&disk, "Data").unwrap();
    assert!(shrunk.size.0 <= 1100 * MIB && shrunk.size.0 > 1090 * MIB, "Data is now {}", shrunk.size.0);
    assert_eq!(shrunk.offset, data.offset);
    assert_eq!(std::fs::read(&data_file).unwrap(), payload, "Data keeps its files when shrunk");
    assert!(storage.resize_partition(number, data.number, ByteSize(1400 * MIB)).is_err(), "growing is not supported yet");

    // --- the Raspberry Pi 3 change ------------------------------------------------
    let before = sector(number, 0);
    storage.apply_rpi3_gpt_hack(number).unwrap();
    let (after, boot) = (sector(number, 0), sector(number, system.offset));
    let reserved_sectors = |s: &[u8; 512]| u64::from(u16::from_le_bytes([s[14], s[15]]));
    println!(
        "\nsector 0: reserved sectors {} -> {}; the FAT boot sector says {}, and starts at sector {}",
        reserved_sectors(&before),
        reserved_sectors(&after),
        reserved_sectors(&boot),
        system.offset / 512
    );
    assert_eq!(&boot[82..87], b"FAT32");
    assert_eq!(reserved_sectors(&after), reserved_sectors(&boot) + system.offset / 512);
    assert_eq!((&after[11..14], &after[16..87]), (&boot[11..14], &boot[16..87]), "the parameter block is copied");
    assert_eq!((&after[..11], &after[87..]), (&before[..11], &before[87..]), "the partition table in sector 0 is untouched");
    let disk = storage.disk(number).unwrap();
    assert_eq!(disk.style, PartitionStyle::Gpt, "the disk is still read as GPT");
    assert_eq!(disk.partitions.len(), reserved + 4);

    // --- type, letters, removal ---------------------------------------------------
    storage.set_partition_type(number, system.number, GptType::Esp).unwrap();
    let disk = storage.disk(number).unwrap();
    show("after making SYSTEM an EFI system partition", &disk);
    assert_eq!(named(&disk, "SYSTEM").unwrap().type_guid, Some(GptType::Esp.guid()));

    storage.remove_letter(number, data.number).unwrap();
    assert_eq!(named(&storage.disk(number).unwrap(), "Data").unwrap().root(), None);
    storage.remove_partition(number, data.number).unwrap();
    let disk = storage.disk(number).unwrap();
    show("at the end", &disk);
    assert!(named(&disk, "Data").is_none());
    assert!(named(&disk, "SYSTEM").is_some() && named(&disk, "Windows").is_some() && named(&disk, "MSR").is_some());
}
