//! Changes to a real disk.
//!
//! New partitions are written with the disk layout I/O controls, which let
//! the kernel maintain both copies of the partition table and allow a
//! partition to be given a name. Everything that involves a volume
//! (formatting, drive letters, shrinking, wiping) is left to `diskpart`,
//! driven by a script. Its output is localised, so success is judged by its
//! exit code and by reading the disk back.

use std::mem::{offset_of, size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_MORE_DATA, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, DeleteVolumeMountPointW, FILE_BEGIN, FILE_SHARE_READ, FILE_SHARE_WRITE, FlushFileBuffers, OPEN_EXISTING, ReadFile,
    SetFilePointerEx, SetVolumeMountPointW, WriteFile,
};
use windows_sys::Win32::System::Com::CoCreateGuid;
use windows_sys::Win32::System::Ioctl::{
    DRIVE_LAYOUT_INFORMATION_EX, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, IOCTL_DISK_SET_DRIVE_LAYOUT_EX, IOCTL_DISK_UPDATE_PROPERTIES,
    PARTITION_INFORMATION_EX, PARTITION_INFORMATION_GPT, PARTITION_STYLE_GPT,
};

use super::{Handle, ioctl, read_one, wide};
use crate::error::{Error, Result};
use crate::functions::{Shell, Tool};
use crate::platform::SystemShell;
use crate::size::ByteSize;
use crate::storage::{
    ALIGNMENT, Disk, FileSystem, GptType, Guid, Partition, PartitionStyle, free_regions, is_fat_boot_sector, place, superfloppy_sector,
};

const MIB: u64 = 1 << 20;
/// Longest name a GPT partition entry can hold, in UTF-16 units.
const MAX_NAME: usize = 36;

/// Detail for working out a problem in the field: printed when the
/// environment variable `WOA_DEPLOYER_TRACE` is set.
fn trace(text: &str) {
    if std::env::var_os("WOA_DEPLOYER_TRACE").is_some() {
        eprintln!("[trace] {text}");
    }
}

fn win32(action: &str, code: u32) -> Error {
    Error::io(action, std::io::Error::from_raw_os_error(code as i32))
}

fn open_for_write(disk: &Disk) -> Result<Handle> {
    let path = wide(&format!(r"\\.\PhysicalDrive{}", disk.number));
    // SAFETY: `path` is a valid NUL-terminated string for the duration of the call.
    let handle = unsafe {
        CreateFileW(path.as_ptr(), GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, null(), OPEN_EXISTING, 0, null_mut())
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return Err(Error::last_os(format!("cannot open disk {} for writing (administrator rights are needed)", disk.number)));
    }
    Ok(Handle(handle))
}

fn existing(disk: &Disk, number: u32) -> Result<&Partition> {
    disk.partition(number).ok_or_else(|| Error::msg(format!("disk {} has no partition {number}", disk.number)))
}

/// Windows applies changes asynchronously: a volume appears, is mounted and
/// reports its file system a moment after the call that caused it returns.
/// Poll the disk until `ready` sees what it is waiting for.
fn wait_for<T>(disk: u32, mut ready: impl FnMut(&Disk) -> Option<T>) -> Result<Option<T>> {
    for _ in 0..60 {
        if let Some(value) = ready(&read_one(disk)?) {
            return Ok(Some(value));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Ok(None)
}

/// The partition table as the kernel reports it.
struct Layout {
    info: DRIVE_LAYOUT_INFORMATION_EX,
    entries: Vec<PARTITION_INFORMATION_EX>,
}

fn read_layout(device: &Handle, disk: u32) -> Result<Layout> {
    let mut buffer = vec![0u64; 4096];
    loop {
        match ioctl(device, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, &[], &mut buffer) {
            Ok(_) => break,
            Err(ERROR_INSUFFICIENT_BUFFER | ERROR_MORE_DATA) if buffer.len() < (1 << 20) => buffer = vec![0u64; buffer.len() * 2],
            Err(code) => return Err(win32(&format!("cannot read the partition table of disk {disk}"), code)),
        }
    }
    let raw = buffer.as_ptr().cast::<DRIVE_LAYOUT_INFORMATION_EX>();
    // SAFETY: the kernel filled the 8-byte aligned buffer with a
    // DRIVE_LAYOUT_INFORMATION_EX followed by `PartitionCount` entries; the
    // count is clamped to what the buffer can hold.
    let (info, entries) = unsafe {
        let info = raw.read();
        let capacity = (std::mem::size_of_val(buffer.as_slice()) - offset_of!(DRIVE_LAYOUT_INFORMATION_EX, PartitionEntry))
            / size_of::<PARTITION_INFORMATION_EX>();
        let first = (&raw const (*raw).PartitionEntry).cast::<PARTITION_INFORMATION_EX>();
        (info, std::slice::from_raw_parts(first, (info.PartitionCount as usize).min(capacity)).to_vec())
    };
    Ok(Layout { info, entries })
}

fn write_layout(device: &Handle, layout: &Layout, disk: u32) -> Result<()> {
    let header = offset_of!(DRIVE_LAYOUT_INFORMATION_EX, PartitionEntry);
    let length = header + layout.entries.len().max(1) * size_of::<PARTITION_INFORMATION_EX>();
    let mut buffer = vec![0u64; length.div_ceil(8)];
    let raw = buffer.as_mut_ptr().cast::<DRIVE_LAYOUT_INFORMATION_EX>();
    // SAFETY: the buffer is zeroed, 8-byte aligned and large enough for the
    // header and every entry written.
    unsafe {
        (&raw mut (*raw).PartitionStyle).write(layout.info.PartitionStyle);
        (&raw mut (*raw).PartitionCount).write(layout.entries.len() as u32);
        (&raw mut (*raw).Anonymous).write(layout.info.Anonymous);
        let first = (&raw mut (*raw).PartitionEntry).cast::<PARTITION_INFORMATION_EX>();
        for (index, entry) in layout.entries.iter().enumerate() {
            let mut entry = *entry;
            entry.RewritePartition = true;
            first.add(index).write(entry);
        }
    }
    // SAFETY: reinterpreting initialised u64 storage as bytes, within its length.
    let bytes = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), length) };
    ioctl(device, IOCTL_DISK_SET_DRIVE_LAYOUT_EX, bytes, &mut [])
        .map_err(|code| win32(&format!("cannot write the partition table of disk {disk}"), code))?;
    // Ask the system to forget its cached layout and look again.
    ioctl(device, IOCTL_DISK_UPDATE_PROPERTIES, &[], &mut [])
        .map_err(|code| win32(&format!("cannot refresh the partition table of disk {disk}"), code))?;
    Ok(())
}

fn raw_guid(guid: Guid) -> windows_sys::core::GUID {
    windows_sys::core::GUID { data1: guid.data1, data2: guid.data2, data3: guid.data3, data4: guid.data4 }
}

pub(super) fn create_partition(disk: &Disk, ty: GptType, name: &str, size: Option<ByteSize>) -> Result<Partition> {
    if disk.style != PartitionStyle::Gpt {
        return Err(Error::msg(format!("disk {} has a {} partition table, not GPT; set the layout first", disk.number, disk.style.name())));
    }
    let name_units: Vec<u16> = name.encode_utf16().collect();
    if name_units.len() > MAX_NAME {
        return Err(Error::msg(format!("the partition name '{name}' is longer than {MAX_NAME} characters")));
    }

    let device = open_for_write(disk)?;
    let mut layout = read_layout(&device, disk.number)?;
    if layout.info.PartitionStyle != PARTITION_STYLE_GPT as u32 {
        return Err(Error::msg(format!("disk {} is not a GPT disk", disk.number)));
    }
    // SAFETY: the union holds its GPT member, as the style just checked says.
    let table = unsafe { layout.info.Anonymous.Gpt };
    let usable_start = table.StartingUsableOffset.max(0) as u64;
    let usable_end = (usable_start + table.UsableLength.max(0) as u64) / ALIGNMENT * ALIGNMENT;
    let regions = free_regions(&disk.partitions, usable_start.max(MIB), usable_end);
    let (offset, length) = place(disk.number, name, &regions, size, u64::from(disk.sector_size))?;

    // SAFETY: GUID is plain data for which all-zero is valid.
    let mut id: windows_sys::core::GUID = unsafe { zeroed() };
    // SAFETY: `id` is a live output location.
    if unsafe { CoCreateGuid(&mut id) } < 0 {
        return Err(Error::msg("cannot generate an identifier for the new partition"));
    }
    let mut entry_name = [0u16; MAX_NAME];
    entry_name[..name_units.len()].copy_from_slice(&name_units);
    // SAFETY: PARTITION_INFORMATION_EX is plain data for which all-zero is valid.
    let mut entry: PARTITION_INFORMATION_EX = unsafe { zeroed() };
    entry.PartitionStyle = PARTITION_STYLE_GPT;
    entry.StartingOffset = offset as i64;
    entry.PartitionLength = length as i64;
    entry.RewritePartition = true;
    entry.Anonymous.Gpt =
        PARTITION_INFORMATION_GPT { PartitionType: raw_guid(ty.guid()), PartitionId: id, Attributes: 0, Name: entry_name };
    layout.entries.push(entry);
    write_layout(&device, &layout, disk.number)?;
    drop(device);

    wait_for(disk.number, |current| current.partitions.iter().find(|p| p.offset == offset).cloned())?
        .ok_or_else(|| Error::msg(format!("the new partition '{name}' did not appear on disk {}", disk.number)))
}

/// Run a `diskpart` script against one disk.
fn diskpart(disk: u32, what: &str, commands: &[String]) -> Result<()> {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let script =
        std::env::temp_dir().join(format!("woa-deployer-{}-{}.diskpart", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
    // `rescan` makes diskpart notice partitions created a moment ago. Every
    // script selects its disk explicitly; a new diskpart has nothing selected,
    // so a failed selection makes the commands after it fail too.
    let mut text = format!("rescan\r\nselect disk {disk}\r\n");
    for command in commands {
        text.push_str(command);
        text.push_str("\r\n");
    }
    std::fs::write(&script, text).map_err(|e| Error::io(format!("cannot write {}", script.display()), e))?;
    let result = SystemShell.run(&Tool::DiskPart.path(), &format!("/s \"{}\"", script.display()), &mut |_| {});
    let _ = std::fs::remove_file(&script);
    let output = result?;
    trace(&format!("diskpart [{}] exited with {}: {}", commands.join("; "), output.code, output.output.trim().replace('\n', " | ")));
    if output.code != 0 {
        let tail: Vec<&str> = output.output.lines().rev().take(2).collect();
        return Err(Error::msg(format!(
            "could not {what} (diskpart exit code {}): {}",
            output.code,
            tail.into_iter().rev().collect::<Vec<_>>().join(" ")
        )));
    }
    Ok(())
}

fn select(number: u32) -> String {
    format!("select partition {number}")
}

fn describe(disk: &Disk, number: u32) -> String {
    format!("partition {number} of disk {}", disk.number)
}

pub(super) fn remove_partition(disk: &Disk, number: u32) -> Result<()> {
    existing(disk, number)?;
    // `override` lets diskpart delete system and reserved partitions too.
    diskpart(disk.number, &format!("remove {}", describe(disk, number)), &[select(number), "delete partition override".into()])?;
    let offset = existing(disk, number)?.offset;
    wait_for(disk.number, |current| current.partitions.iter().all(|p| p.offset != offset).then_some(()))?;
    Ok(())
}

pub(super) fn set_partition_type(disk: &Disk, number: u32, ty: GptType) -> Result<()> {
    existing(disk, number)?;
    diskpart(
        disk.number,
        &format!("change the type of {}", describe(disk, number)),
        &[select(number), format!("set id={} override", ty.guid())],
    )?;
    wait_for(disk.number, |current| (current.partition(number)?.type_guid == Some(ty.guid())).then_some(()))?;
    Ok(())
}

pub(super) fn format(disk: &Disk, number: u32, file_system: FileSystem, label: &str) -> Result<()> {
    existing(disk, number)?;
    file_system.check_label(label)?;
    let label_option = if label.is_empty() { String::new() } else { format!(" label=\"{label}\"") };
    diskpart(
        disk.number,
        &format!("format {} as {}", describe(disk, number), file_system.name()),
        &[select(number), format!("format fs={}{label_option} quick", file_system.name().to_ascii_lowercase())],
    )?;
    wait_for(disk.number, |current| {
        let volume = current.partition(number)?.volume.as_ref()?;
        volume.file_system.eq_ignore_ascii_case(file_system.name()).then_some(())
    })?;
    Ok(())
}

pub(super) fn assign_letter(disk: &Disk, number: u32) -> Result<char> {
    let letter_of = |disk: &Disk| disk.partition(number)?.volume.as_ref()?.letter;
    existing(disk, number)?;
    if let Some(letter) = letter_of(disk) {
        return Ok(letter);
    }
    // Name the letter rather than let Windows pick, so there is no doubt
    // afterwards about which one to look for.
    let taken = super::drive_letters();
    let letter = ('D'..='Z').find(|letter| !taken.contains(letter)).ok_or_else(|| Error::msg("there is no free drive letter left"))?;
    let what = format!("mount {} on {letter}:", describe(disk, number));

    // The mount point API is immediate and works on the volume directly.
    // diskpart is the fallback, for a volume that has no name yet.
    let mounted = match super::volume_name(disk.number, number) {
        Some(volume) => {
            let (point, volume_w) = (wide(&format!(r"{letter}:\")), wide(&volume));
            // SAFETY: both strings are NUL-terminated and outlive the call.
            let ok = unsafe { SetVolumeMountPointW(point.as_ptr(), volume_w.as_ptr()) } != 0;
            trace(&format!(
                "{what} through {volume}: {}",
                if ok { "done".to_string() } else { std::io::Error::last_os_error().to_string() }
            ));
            ok
        }
        None => {
            trace(&format!("{what}: the partition has no volume name yet"));
            false
        }
    };
    if !mounted {
        diskpart(disk.number, &what, &[select(number), format!("assign letter={letter}")])?;
    }
    wait_for(disk.number, |current| (letter_of(current) == Some(letter)).then_some(letter))?
        .ok_or_else(|| Error::msg(format!("{} did not appear on {letter}: after being mounted there", describe(disk, number))))
}

pub(super) fn remove_letter(disk: &Disk, number: u32) -> Result<()> {
    let letter_of = |disk: &Disk| disk.partition(number)?.volume.as_ref()?.letter;
    existing(disk, number)?;
    let Some(letter) = letter_of(disk) else { return Ok(()) };
    let what = format!("unmount {} from {letter}:", describe(disk, number));
    let point = wide(&format!(r"{letter}:\"));
    // SAFETY: the string is NUL-terminated and outlives the call.
    if unsafe { DeleteVolumeMountPointW(point.as_ptr()) } == 0 {
        trace(&format!("{what}: {}", std::io::Error::last_os_error()));
        diskpart(disk.number, &what, &[select(number), format!("remove letter={letter}")])?;
    }
    wait_for(disk.number, |current| letter_of(current).is_none().then_some(()))?;
    Ok(())
}

pub(super) fn resize_partition(disk: &Disk, number: u32, size: ByteSize) -> Result<()> {
    let current = existing(disk, number)?.size;
    if size >= current {
        return Err(Error::NotImplemented(format!("growing a partition ({} from {current} to {size})", describe(disk, number))));
    }
    // diskpart shrinks in whole MiB; round up so at least the requested space is freed.
    let amount = (current.0 - size.0).div_ceil(MIB);
    diskpart(
        disk.number,
        &format!("shrink {} by {amount} MiB", describe(disk, number)),
        &[select(number), format!("shrink desired={amount} minimum={amount}")],
    )?;
    wait_for(disk.number, |now| (now.partition(number)?.size < current).then_some(()))?;
    Ok(())
}

pub(super) fn clear(disk: &Disk, style: PartitionStyle) -> Result<()> {
    let convert = match style {
        PartitionStyle::Gpt => "convert gpt",
        PartitionStyle::Mbr => "convert mbr",
        PartitionStyle::Raw => return Err(Error::msg("a disk can be given a GPT or MBR layout, not RAW")),
    };
    diskpart(disk.number, &format!("erase disk {}", disk.number), &["clean".into(), convert.into()])?;
    wait_for(disk.number, |current| (current.style == style).then_some(()))?;
    Ok(())
}

fn seek(device: &Handle, offset: u64) -> Result<()> {
    // SAFETY: the handle is live; the new position is not requested back.
    if unsafe { SetFilePointerEx(device.0, offset as i64, null_mut(), FILE_BEGIN) } == 0 {
        return Err(Error::last_os("cannot seek on the disk"));
    }
    Ok(())
}

fn read_sector(device: &Handle, offset: u64) -> Result<[u8; 512]> {
    let mut sector = [0u8; 512];
    let mut read = 0u32;
    seek(device, offset)?;
    // SAFETY: `sector` is writable for the length passed and `read` is a live output.
    if unsafe { ReadFile(device.0, sector.as_mut_ptr(), 512, &mut read, null_mut()) } == 0 || read != 512 {
        return Err(Error::last_os(format!("cannot read the sector at offset {offset}")));
    }
    Ok(sector)
}

fn write_sector(device: &Handle, offset: u64, sector: &[u8; 512]) -> Result<()> {
    let mut written = 0u32;
    seek(device, offset)?;
    // SAFETY: `sector` is readable for the length passed and `written` is a live output.
    if unsafe { WriteFile(device.0, sector.as_ptr(), 512, &mut written, null_mut()) } == 0 || written != 512 {
        return Err(Error::last_os(format!("cannot write the sector at offset {offset}")));
    }
    // SAFETY: the handle is live.
    unsafe { FlushFileBuffers(device.0) };
    Ok(())
}

pub(super) fn apply_rpi3_gpt_hack(disk: &Disk) -> Result<()> {
    if disk.sector_size != 512 {
        return Err(Error::msg(format!(
            "disk {} has {}-byte sectors; only 512-byte sectors are supported here",
            disk.number, disk.sector_size
        )));
    }
    let device = open_for_write(disk)?;
    let mut partitions: Vec<&Partition> = disk.partitions.iter().collect();
    partitions.sort_by_key(|partition| partition.offset);
    for partition in partitions {
        let boot = read_sector(&device, partition.offset)?;
        if is_fat_boot_sector(&boot) {
            let first = read_sector(&device, 0)?;
            let patched = superfloppy_sector(&first, &boot, partition.offset / 512)?;
            return write_sector(&device, 0, &patched);
        }
    }
    Err(Error::msg(format!("disk {} has no FAT partition for the firmware to boot from; format the system partition first", disk.number)))
}
