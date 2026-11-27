//! Real disks, read through Win32 device I/O controls.
//!
//! Reading the layout needs no special rights: every query here works on a
//! handle opened without read or write access. Changes are in [`modify`].

mod modify;

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER, ERROR_MORE_DATA, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetDiskFreeSpaceExW,
    GetLogicalDrives, GetVolumeInformationW, GetVolumePathNamesForVolumeNameW, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    DISK_GEOMETRY_EX, DRIVE_LAYOUT_INFORMATION_EX, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, IOCTL_DISK_GET_DRIVE_LAYOUT_EX,
    IOCTL_STORAGE_GET_DEVICE_NUMBER, IOCTL_STORAGE_QUERY_PROPERTY, PARTITION_INFORMATION_EX, PARTITION_STYLE_GPT, PARTITION_STYLE_MBR,
    PropertyStandardQuery, STORAGE_DEVICE_DESCRIPTOR, STORAGE_DEVICE_NUMBER, STORAGE_PROPERTY_QUERY, StorageDeviceProperty,
};
use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;

use crate::error::{Error, Result};
use crate::size::ByteSize;
use crate::storage::{Disk, FileSystem, GptType, Guid, Partition, PartitionStyle, Storage, Volume};

/// Highest physical drive number probed. Windows numbers disks densely from
/// zero, but removed devices can leave holes.
const MAX_DISKS: u32 = 64;
const FILE_DEVICE_DISK: u32 = 0x07;

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateFileW and is closed exactly once.
        unsafe { CloseHandle(self.0) };
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn from_wide(buffer: &[u16]) -> String {
    let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

/// Open a device for metadata queries only (no read or write access).
fn open(path: &str) -> Option<Handle> {
    let path = wide(path);
    // SAFETY: `path` is a valid NUL-terminated string for the duration of the call.
    let handle = unsafe { CreateFileW(path.as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, null(), OPEN_EXISTING, 0, null_mut()) };
    (handle != INVALID_HANDLE_VALUE && !handle.is_null()).then_some(Handle(handle))
}

/// Run a device I/O control whose output lands in `output`, a buffer of
/// `u64` so that any structure read from it is suitably aligned.
fn ioctl(handle: &Handle, code: u32, input: &[u8], output: &mut [u64]) -> std::result::Result<usize, u32> {
    let mut returned = 0u32;
    // SAFETY: both buffers are valid for the lengths passed and outlive the call.
    let ok = unsafe {
        DeviceIoControl(
            handle.0,
            code,
            if input.is_empty() { null() } else { input.as_ptr().cast::<c_void>() },
            input.len() as u32,
            if output.is_empty() { null_mut() } else { output.as_mut_ptr().cast::<c_void>() },
            std::mem::size_of_val(output) as u32,
            &mut returned,
            null_mut(),
        )
    };
    // SAFETY: GetLastError has no preconditions.
    if ok == 0 { Err(unsafe { GetLastError() }) } else { Ok(returned as usize) }
}

fn guid(raw: windows_sys::core::GUID) -> Guid {
    Guid::new(raw.data1, raw.data2, raw.data3, raw.data4)
}

/// A mounted volume and the partition it lives on.
struct MountedVolume {
    disk: u32,
    partition: u32,
    volume: Volume,
}

/// The disk and partition a volume or drive is on, if it is on a disk.
fn device_number(device: &Handle) -> Option<(u32, u32)> {
    let mut buffer = [0u64; 4];
    ioctl(device, IOCTL_STORAGE_GET_DEVICE_NUMBER, &[], &mut buffer).ok()?;
    // SAFETY: the buffer is larger than and at least as aligned as STORAGE_DEVICE_NUMBER.
    let number = unsafe { buffer.as_ptr().cast::<STORAGE_DEVICE_NUMBER>().read() };
    let on_disk = number.DeviceType == FILE_DEVICE_DISK && number.PartitionNumber != 0 && number.PartitionNumber != u32::MAX;
    on_disk.then_some((number.DeviceNumber, number.PartitionNumber))
}

/// Label, file system and size of the volume at `root`, a path ending in a
/// backslash. The label and file system are empty when it is not formatted.
fn volume_details(root: &str) -> (String, String, u64) {
    let root = wide(root);
    let mut label = [0u16; 262];
    let mut file_system = [0u16; 262];
    // SAFETY: all pointers refer to live buffers of the stated sizes; the rest are optional.
    let formatted = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            label.as_mut_ptr(),
            label.len() as u32,
            null_mut(),
            null_mut(),
            null_mut(),
            file_system.as_mut_ptr(),
            file_system.len() as u32,
        )
    } != 0;
    let mut total = 0u64;
    // SAFETY: `total` is a valid output location; the other outputs are optional.
    unsafe { GetDiskFreeSpaceExW(root.as_ptr(), null_mut(), &mut total, null_mut()) };
    if formatted { (from_wide(&label), from_wide(&file_system), total) } else { (String::new(), String::new(), total) }
}

/// Every volume name the mount manager knows: `\\?\Volume{...}\`.
fn volume_names() -> Vec<String> {
    let mut names = Vec::new();
    let mut name = [0u16; 512];
    // SAFETY: `name` is writable for the length passed.
    let search = unsafe { FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32) };
    if search == INVALID_HANDLE_VALUE {
        return names;
    }
    loop {
        names.push(from_wide(&name));
        // SAFETY: `search` is a live search handle and `name` is writable.
        if unsafe { FindNextVolumeW(search, name.as_mut_ptr(), name.len() as u32) } == 0 {
            break;
        }
    }
    // SAFETY: `search` came from FindFirstVolumeW and is closed exactly once.
    unsafe { FindVolumeClose(search) };
    names
}

/// The drive letter a volume name is mounted on, if any.
fn letter_of_volume(name: &str) -> Option<char> {
    let name = wide(name);
    let mut paths = [0u16; 1024];
    let mut length = 0u32;
    // SAFETY: all pointers refer to live buffers of the stated sizes.
    if unsafe { GetVolumePathNamesForVolumeNameW(name.as_ptr(), paths.as_mut_ptr(), paths.len() as u32, &mut length) } == 0 {
        return None;
    }
    paths[..(length as usize).min(paths.len())]
        .split(|c| *c == 0)
        .map(String::from_utf16_lossy)
        .find(|path| path.len() == 3 && path.ends_with(":\\"))
        .and_then(|path| path.chars().next())
        .map(|letter| letter.to_ascii_uppercase())
}

fn volumes() -> Vec<MountedVolume> {
    let mut found: Vec<MountedVolume> = Vec::new();
    // First every volume the mount manager lists by name.
    for name in volume_names() {
        let Some((disk, partition)) = open(name.trim_end_matches('\\')).and_then(|device| device_number(&device)) else { continue };
        let (label, file_system, size) = volume_details(&name);
        found.push(MountedVolume {
            disk,
            partition,
            volume: Volume { label, file_system, size: ByteSize(size), letter: letter_of_volume(&name) },
        });
    }
    // Then every drive letter. A letter is the authority on where a volume is
    // mounted, and reaches volumes the first pass may not have listed.
    for letter in drive_letters() {
        let Some((disk, partition)) = open(&format!(r"\\.\{letter}:")).and_then(|device| device_number(&device)) else { continue };
        match found.iter_mut().find(|known| known.disk == disk && known.partition == partition) {
            Some(known) => known.volume.letter = Some(letter),
            None => {
                let (label, file_system, size) = volume_details(&format!(r"{letter}:\"));
                found.push(MountedVolume {
                    disk,
                    partition,
                    volume: Volume { label, file_system, size: ByteSize(size), letter: Some(letter) },
                });
            }
        }
    }
    found
}

/// The mount manager's name for the volume on a partition, if it has one.
fn volume_name(disk: u32, partition: u32) -> Option<String> {
    volume_names()
        .into_iter()
        .find(|name| open(name.trim_end_matches('\\')).and_then(|device| device_number(&device)) == Some((disk, partition)))
}

/// A line for every volume and drive letter, saying where it is. For
/// working out why a partition is not mounted where it is expected.
pub fn volume_report() -> Vec<String> {
    let mut lines = Vec::new();
    for name in volume_names() {
        let place = match open(name.trim_end_matches('\\')).map(|device| device_number(&device)) {
            None => "cannot be opened".to_string(),
            Some(None) => "not on a disk partition".to_string(),
            Some(Some((disk, partition))) => format!("disk {disk} partition {partition}"),
        };
        let (label, file_system, _) = volume_details(&name);
        let letter = letter_of_volume(&name).map_or("no letter".to_string(), |letter| format!("{letter}:"));
        lines.push(format!("{name} -> {place}, {letter}, file system '{file_system}', label '{label}'"));
    }
    for letter in drive_letters() {
        let place = match open(&format!(r"\\.\{letter}:")).map(|device| device_number(&device)) {
            None => "cannot be opened".to_string(),
            Some(None) => "not on a disk partition".to_string(),
            Some(Some((disk, partition))) => format!("disk {disk} partition {partition}"),
        };
        lines.push(format!("{letter}: -> {place}"));
    }
    lines
}

/// Drive letters currently in use.
pub fn drive_letters() -> Vec<char> {
    // SAFETY: GetLogicalDrives has no preconditions.
    let mask = unsafe { GetLogicalDrives() };
    ('A'..='Z').enumerate().filter(|(bit, _)| mask & (1 << bit) != 0).map(|(_, letter)| letter).collect()
}

fn windows_drive_letter() -> Option<char> {
    let mut buffer = [0u16; 300];
    // SAFETY: `buffer` is writable for the length passed.
    let length = unsafe { GetSystemWindowsDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) };
    let path = from_wide(&buffer[..(length as usize).min(buffer.len())]);
    path.chars().next().filter(|_| path.chars().nth(1) == Some(':')).map(|c| c.to_ascii_uppercase())
}

fn read_disk(number: u32, mounted: &[MountedVolume], system_letter: Option<char>) -> Option<Disk> {
    let device = open(&format!(r"\\.\PhysicalDrive{number}"))?;

    let mut geometry_buffer = [0u64; 32];
    ioctl(&device, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], &mut geometry_buffer).ok()?;
    // SAFETY: the buffer is larger than and at least as aligned as DISK_GEOMETRY_EX.
    let geometry = unsafe { geometry_buffer.as_ptr().cast::<DISK_GEOMETRY_EX>().read() };

    let (friendly_name, removable) = describe_device(&device);

    // Room for the 128 entries of a full GPT, growing if a disk has more.
    let mut layout_buffer = vec![0u64; 4096];
    loop {
        match ioctl(&device, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, &[], &mut layout_buffer) {
            Ok(_) => break,
            Err(ERROR_INSUFFICIENT_BUFFER | ERROR_MORE_DATA) if layout_buffer.len() < (1 << 20) => {
                layout_buffer = vec![0u64; layout_buffer.len() * 2];
            }
            Err(_) => return None,
        }
    }
    let layout = layout_buffer.as_ptr().cast::<DRIVE_LAYOUT_INFORMATION_EX>();
    // SAFETY: the kernel filled the buffer with a DRIVE_LAYOUT_INFORMATION_EX
    // followed by `PartitionCount` entries, and the buffer is 8-byte aligned.
    let (style, count) = unsafe { ((*layout).PartitionStyle as i32, (*layout).PartitionCount as usize) };
    let capacity = (std::mem::size_of_val(layout_buffer.as_slice()) - std::mem::offset_of!(DRIVE_LAYOUT_INFORMATION_EX, PartitionEntry))
        / size_of::<PARTITION_INFORMATION_EX>();
    // SAFETY: as above; the entry count is clamped to what the buffer holds.
    let entries = unsafe {
        std::slice::from_raw_parts(std::ptr::addr_of!((*layout).PartitionEntry).cast::<PARTITION_INFORMATION_EX>(), count.min(capacity))
    };

    let style = match style {
        PARTITION_STYLE_GPT => PartitionStyle::Gpt,
        PARTITION_STYLE_MBR => PartitionStyle::Mbr,
        _ => PartitionStyle::Raw,
    };
    let mut partitions = Vec::new();
    for entry in entries {
        if entry.PartitionNumber == 0 || entry.PartitionLength <= 0 {
            continue;
        }
        let (name, type_guid) = match style {
            // SAFETY: the union member read matches the partition style reported for this entry.
            PartitionStyle::Gpt => unsafe { (from_wide(&entry.Anonymous.Gpt.Name), Some(guid(entry.Anonymous.Gpt.PartitionType))) },
            _ => (String::new(), None),
        };
        let volume = mounted.iter().find(|m| m.disk == number && m.partition == entry.PartitionNumber).map(|m| Volume {
            size: if m.volume.size.0 == 0 { ByteSize(entry.PartitionLength as u64) } else { m.volume.size },
            ..m.volume.clone()
        });
        partitions.push(Partition {
            number: entry.PartitionNumber,
            name,
            type_guid,
            offset: entry.StartingOffset as u64,
            size: ByteSize(entry.PartitionLength as u64),
            volume,
        });
    }
    partitions.sort_by_key(|p| p.number);

    let is_system = system_letter.is_some() && partitions.iter().any(|p| p.volume.as_ref().and_then(|v| v.letter) == system_letter);
    Some(Disk {
        number,
        friendly_name,
        size: ByteSize(geometry.DiskSize.max(0) as u64),
        sector_size: geometry.Geometry.BytesPerSector.max(1),
        style,
        is_system,
        removable,
        partitions,
    })
}

/// Vendor and product strings, and whether the media is removable.
fn describe_device(device: &Handle) -> (String, bool) {
    // SAFETY: STORAGE_PROPERTY_QUERY is plain data for which all-zero is valid.
    let mut query: STORAGE_PROPERTY_QUERY = unsafe { zeroed() };
    query.PropertyId = StorageDeviceProperty;
    query.QueryType = PropertyStandardQuery;
    // SAFETY: `query` is a live, initialised value of exactly this size.
    let input = unsafe { std::slice::from_raw_parts((&raw const query).cast::<u8>(), size_of::<STORAGE_PROPERTY_QUERY>()) };
    let mut buffer = [0u64; 256];
    let Ok(returned) = ioctl(device, IOCTL_STORAGE_QUERY_PROPERTY, input, &mut buffer) else {
        return (String::new(), false);
    };
    if returned < size_of::<STORAGE_DEVICE_DESCRIPTOR>() {
        return (String::new(), false);
    }
    // SAFETY: the kernel wrote at least a STORAGE_DEVICE_DESCRIPTOR into the aligned buffer.
    let descriptor = unsafe { buffer.as_ptr().cast::<STORAGE_DEVICE_DESCRIPTOR>().read() };
    // SAFETY: reinterpreting initialised u64 storage as bytes, within its length.
    let bytes = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), returned.min(std::mem::size_of_val(&buffer))) };
    let text = |offset: u32| {
        let start = offset as usize;
        if start == 0 || start >= bytes.len() {
            return String::new();
        }
        let end = bytes[start..].iter().position(|b| *b == 0).map_or(bytes.len(), |n| start + n);
        String::from_utf8_lossy(&bytes[start..end]).trim().to_string()
    };
    let name = [text(descriptor.VendorIdOffset), text(descriptor.ProductIdOffset)]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (name, descriptor.RemovableMedia)
}

/// Every disk that currently has media, with its partitions and volumes.
pub fn list_disks() -> Vec<Disk> {
    let mounted = volumes();
    let system_letter = windows_drive_letter();
    (0..MAX_DISKS).filter_map(|number| read_disk(number, &mounted, system_letter)).collect()
}

/// The machine's real disks.
///
/// Every disk can be read. At most one, named when the value is created, can
/// be changed: a script cannot reach any other disk, whatever numbers it
/// passes to its functions.
#[derive(Default)]
pub struct WinStorage {
    target: Option<u32>,
}

impl WinStorage {
    /// Reads any disk and changes none.
    pub fn read_only() -> WinStorage {
        WinStorage { target: None }
    }

    /// Reads any disk and may change `target`.
    pub fn for_disk(target: u32) -> WinStorage {
        WinStorage { target: Some(target) }
    }

    /// The disk, provided it is the one this value may change. The disk that
    /// holds the running Windows is refused even if it was named.
    fn writable(&self, number: u32) -> Result<Disk> {
        if self.target != Some(number) {
            return Err(Error::msg(match self.target {
                Some(target) => format!("refusing to modify disk {number}: only disk {target} was selected for this run"),
                None => format!("refusing to modify disk {number}: no disk was selected for this run"),
            }));
        }
        let disk = read_one(number)?;
        if disk.is_system {
            return Err(Error::msg(format!(
                "refusing to modify disk {number} ({}): it holds the running Windows installation",
                disk.friendly_name
            )));
        }
        Ok(disk)
    }
}

/// One disk, read afresh.
fn read_one(number: u32) -> Result<Disk> {
    read_disk(number, &volumes(), windows_drive_letter()).ok_or_else(|| Error::msg(format!("there is no disk {number}")))
}

impl Storage for WinStorage {
    fn can_modify(&self) -> bool {
        self.target.is_some()
    }

    fn disks(&mut self) -> Result<Vec<Disk>> {
        Ok(list_disks())
    }

    fn create_partition(&mut self, disk: u32, ty: GptType, name: &str, size: Option<ByteSize>) -> Result<Partition> {
        modify::create_partition(&self.writable(disk)?, ty, name, size)
    }

    fn remove_partition(&mut self, disk: u32, partition: u32) -> Result<()> {
        modify::remove_partition(&self.writable(disk)?, partition)
    }

    fn set_partition_type(&mut self, disk: u32, partition: u32, ty: GptType) -> Result<()> {
        modify::set_partition_type(&self.writable(disk)?, partition, ty)
    }

    fn resize_partition(&mut self, disk: u32, partition: u32, size: ByteSize) -> Result<()> {
        modify::resize_partition(&self.writable(disk)?, partition, size)
    }

    fn format(&mut self, disk: u32, partition: u32, file_system: FileSystem, label: &str) -> Result<()> {
        modify::format(&self.writable(disk)?, partition, file_system, label)
    }

    fn assign_letter(&mut self, disk: u32, partition: u32) -> Result<char> {
        modify::assign_letter(&self.writable(disk)?, partition)
    }

    fn remove_letter(&mut self, disk: u32, partition: u32) -> Result<()> {
        modify::remove_letter(&self.writable(disk)?, partition)
    }

    fn clear(&mut self, disk: u32, style: PartitionStyle) -> Result<()> {
        modify::clear(&self.writable(disk)?, style)
    }

    fn apply_rpi3_gpt_hack(&mut self, disk: u32) -> Result<()> {
        modify::apply_rpi3_gpt_hack(&self.writable(disk)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_disk_is_found_and_marked() {
        let disks = list_disks();
        let system: Vec<&Disk> = disks.iter().filter(|disk| disk.is_system).collect();
        assert_eq!(system.len(), 1, "exactly one disk holds the running Windows: {disks:#?}");
        assert!(system[0].size.0 > 0 && system[0].sector_size >= 512);
        assert!(system[0].partitions.iter().any(|partition| partition.root().is_some()), "its Windows volume has a drive letter");
    }

    /// These only ask whether a disk may be changed; nothing is changed.
    #[test]
    fn only_the_selected_disk_may_be_changed_and_never_the_system_disk() {
        let system = list_disks().into_iter().find(|disk| disk.is_system).expect("a system disk").number;
        let refusal = |storage: WinStorage, disk: u32| storage.writable(disk).unwrap_err().to_string();

        assert!(refusal(WinStorage::read_only(), system).contains("no disk was selected"));
        assert!(refusal(WinStorage::for_disk(system + 1), system).contains(&format!("only disk {} was selected", system + 1)));
        assert!(refusal(WinStorage::for_disk(system), system).contains("holds the running Windows"));
        assert!(refusal(WinStorage::for_disk(4000), 4000).contains("there is no disk 4000"));
        assert!(!WinStorage::read_only().can_modify() && WinStorage::for_disk(1).can_modify());
    }
}
