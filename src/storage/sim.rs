//! An in-memory model of disks, used for dry runs and tests.
//!
//! It applies the same operations a real backend would, to a copy of the
//! partition layout, so a dry run can show what a script would do to a
//! particular disk and catch problems such as running out of space.

use crate::error::{Error, Result};
use crate::size::ByteSize;
use crate::storage::{Disk, FileSystem, GptType, Partition, PartitionStyle, Storage, Volume};

const MIB: u64 = 1 << 20;
/// Partitions start on 1 MiB boundaries, as Windows places them.
const ALIGNMENT: u64 = MIB;
/// Windows refuses to format FAT32 volumes larger than this.
const FAT32_MAX: u64 = 32 << 30;

pub struct SimStorage {
    disks: Vec<Disk>,
    /// Drive letters already in use outside the simulation.
    taken_letters: Vec<char>,
}

impl SimStorage {
    pub fn new(disks: Vec<Disk>, taken_letters: Vec<char>) -> Self {
        SimStorage { disks, taken_letters }
    }

    /// An empty, uninitialised removable disk such as a fresh SD card.
    pub fn blank_disk(number: u32, size: ByteSize) -> Disk {
        Disk {
            number,
            friendly_name: "Simulated blank disk".into(),
            size,
            sector_size: 512,
            style: PartitionStyle::Raw,
            is_system: false,
            removable: true,
            partitions: Vec::new(),
        }
    }

    /// A made-up 32 GB phone in mass storage mode with a Windows Phone style
    /// layout and no free space. The partition names are the ones the Lumia
    /// scripts look for; the sizes are illustrative, not a dump of a device.
    pub fn phone_disk(number: u32) -> Disk {
        let size = ByteSize(31_268_536_320);
        let mut offset = MIB;
        let mut partitions = Vec::new();
        // Name, size (0 for "the rest"), and file system with label if formatted.
        type Entry = (&'static str, u64, Option<(&'static str, &'static str)>);
        let layout: [Entry; 4] = [
            ("DPP", 8 * MIB, None),
            ("EFIESP", 64 * MIB, Some(("FAT", "EFIESP"))),
            ("MainOS", 3072 * MIB, Some(("NTFS", "MainOS"))),
            ("Data", 0, Some(("NTFS", "Data"))),
        ];
        for (index, (name, length, volume)) in layout.into_iter().enumerate() {
            let length = if length == 0 { (size.0 - MIB - offset) / ALIGNMENT * ALIGNMENT } else { length };
            partitions.push(Partition {
                number: index as u32 + 1,
                name: name.into(),
                type_guid: Some(GptType::Basic.guid()),
                offset,
                size: ByteSize(length),
                volume: volume.map(|(file_system, label)| Volume {
                    label: label.into(),
                    file_system: file_system.into(),
                    size: ByteSize(length),
                    letter: None,
                }),
            });
            offset += length;
        }
        Disk {
            number,
            friendly_name: "Simulated phone (mass storage mode)".into(),
            size,
            sector_size: 512,
            style: PartitionStyle::Gpt,
            is_system: false,
            removable: true,
            partitions,
        }
    }

    /// Build a simulated disk from a profile name: `phone`, `blank` or
    /// `blank:<size>` (for example `blank:64GB`).
    pub fn profile(spec: &str, number: u32) -> Result<Disk> {
        let (name, argument) = match spec.split_once(':') {
            Some((name, argument)) => (name, Some(argument)),
            None => (spec, None),
        };
        match (name.to_ascii_lowercase().as_str(), argument) {
            ("phone", None) => Ok(Self::phone_disk(number)),
            ("blank", None) => Ok(Self::blank_disk(number, ByteSize::from_gb(32))),
            ("blank", Some(size)) => Ok(Self::blank_disk(number, size.parse()?)),
            _ => Err(Error::msg(format!("unknown simulated disk '{spec}'; use phone, blank or blank:<size>"))),
        }
    }

    fn disk_mut(&mut self, number: u32) -> Result<&mut Disk> {
        self.disks.iter_mut().find(|disk| disk.number == number).ok_or_else(|| Error::msg(format!("there is no disk {number}")))
    }

    fn partition_mut(&mut self, disk: u32, partition: u32) -> Result<&mut Partition> {
        self.disk_mut(disk)?
            .partitions
            .iter_mut()
            .find(|p| p.number == partition)
            .ok_or_else(|| Error::msg(format!("disk {disk} has no partition {partition}")))
    }

    fn letters_in_use(&self) -> Vec<char> {
        let simulated = self.disks.iter().flat_map(|d| &d.partitions).filter_map(|p| p.volume.as_ref()?.letter);
        self.taken_letters.iter().copied().chain(simulated).collect()
    }
}

/// Free regions of a disk as `(start, length)`, in ascending order.
fn gaps(disk: &Disk) -> Vec<(u64, u64)> {
    let usable_end = disk.size.0.saturating_sub(MIB) / ALIGNMENT * ALIGNMENT;
    let mut occupied: Vec<(u64, u64)> = disk.partitions.iter().map(|p| (p.offset, p.offset + p.size.0)).collect();
    occupied.sort_unstable();
    let mut gaps = Vec::new();
    let mut cursor = MIB;
    for (start, end) in occupied.into_iter().chain([(usable_end, usable_end)]) {
        let aligned = cursor.div_ceil(ALIGNMENT) * ALIGNMENT;
        if start > aligned {
            gaps.push((aligned, start - aligned));
        }
        cursor = cursor.max(end);
    }
    gaps
}

impl Storage for SimStorage {
    fn disks(&mut self) -> Result<Vec<Disk>> {
        Ok(self.disks.clone())
    }

    fn create_partition(&mut self, disk: u32, ty: GptType, name: &str, size: Option<ByteSize>) -> Result<Partition> {
        let target = self.disk_mut(disk)?;
        if target.style != PartitionStyle::Gpt {
            return Err(Error::msg(format!("disk {disk} has a {} partition table, not GPT; set the layout first", target.style.name())));
        }
        let sector = u64::from(target.sector_size);
        let gaps = gaps(target);
        let largest = gaps.iter().map(|gap| gap.1).max().unwrap_or(0);
        let (offset, length) = match size {
            Some(size) => {
                let length = size.0.div_ceil(sector) * sector;
                let gap = gaps.iter().find(|gap| gap.1 >= length).ok_or_else(|| {
                    Error::msg(format!(
                        "not enough free space on disk {disk} for a {size} partition: the largest free region is {}",
                        ByteSize(largest)
                    ))
                })?;
                (gap.0, length)
            }
            None => {
                let gap = gaps
                    .iter()
                    .max_by_key(|gap| gap.1)
                    .filter(|gap| gap.1 >= ALIGNMENT)
                    .ok_or_else(|| Error::msg(format!("there is no free space left on disk {disk} for partition '{name}'")))?;
                (gap.0, gap.1 / sector * sector)
            }
        };
        let partition = Partition {
            number: target.partitions.iter().map(|p| p.number).max().unwrap_or(0) + 1,
            name: name.to_string(),
            type_guid: Some(ty.guid()),
            offset,
            size: ByteSize(length),
            volume: None,
        };
        target.partitions.push(partition.clone());
        Ok(partition)
    }

    fn remove_partition(&mut self, disk: u32, partition: u32) -> Result<()> {
        self.partition_mut(disk, partition)?;
        self.disk_mut(disk)?.partitions.retain(|p| p.number != partition);
        Ok(())
    }

    fn set_partition_type(&mut self, disk: u32, partition: u32, ty: GptType) -> Result<()> {
        self.partition_mut(disk, partition)?.type_guid = Some(ty.guid());
        Ok(())
    }

    fn resize_partition(&mut self, disk: u32, partition: u32, size: ByteSize) -> Result<()> {
        let target = self.disk_mut(disk)?;
        let sector = u64::from(target.sector_size);
        let length = size.0 / sector * sector;
        let current = target.partition(partition).ok_or_else(|| Error::msg(format!("disk {disk} has no partition {partition}")))?.clone();
        if length == 0 {
            return Err(Error::msg(format!("partition {partition} of disk {disk} cannot be resized to nothing")));
        }
        if length > current.size.0 {
            let limit = target
                .partitions
                .iter()
                .map(|p| p.offset)
                .filter(|offset| *offset > current.offset)
                .min()
                .unwrap_or(target.size.0.saturating_sub(MIB));
            if current.offset + length > limit {
                return Err(Error::msg(format!(
                    "partition {partition} of disk {disk} cannot grow to {size}: only {} is free after it",
                    ByteSize(limit - current.offset - current.size.0)
                )));
            }
        }
        let target = self.partition_mut(disk, partition)?;
        target.size = ByteSize(length);
        if let Some(volume) = &mut target.volume {
            volume.size = ByteSize(length);
        }
        Ok(())
    }

    fn format(&mut self, disk: u32, partition: u32, file_system: FileSystem, label: &str) -> Result<()> {
        let target = self.partition_mut(disk, partition)?;
        if file_system == FileSystem::Fat32 && target.size.0 > FAT32_MAX {
            return Err(Error::msg(format!(
                "partition {partition} of disk {disk} is {}, too large for FAT32 (Windows formats at most 32 GiB)",
                target.size
            )));
        }
        let letter = target.volume.as_ref().and_then(|volume| volume.letter);
        target.volume = Some(Volume { label: label.to_string(), file_system: file_system.name().into(), size: target.size, letter });
        Ok(())
    }

    fn assign_letter(&mut self, disk: u32, partition: u32) -> Result<char> {
        if let Some(letter) = self.partition_mut(disk, partition)?.volume.as_ref().and_then(|v| v.letter) {
            return Ok(letter);
        }
        let in_use = self.letters_in_use();
        let letter = ('D'..='Z').find(|letter| !in_use.contains(letter)).ok_or_else(|| Error::msg("there is no free drive letter left"))?;
        let target = self.partition_mut(disk, partition)?;
        let size = target.size;
        target.volume.get_or_insert_with(|| Volume { label: String::new(), file_system: String::new(), size, letter: None }).letter =
            Some(letter);
        Ok(letter)
    }

    fn remove_letter(&mut self, disk: u32, partition: u32) -> Result<()> {
        if let Some(volume) = &mut self.partition_mut(disk, partition)?.volume {
            volume.letter = None;
        }
        Ok(())
    }

    fn clear(&mut self, disk: u32, style: PartitionStyle) -> Result<()> {
        let target = self.disk_mut(disk)?;
        target.partitions.clear();
        target.style = style;
        if style == PartitionStyle::Gpt {
            // Windows adds this partition whenever it initialises a GPT disk.
            target.partitions.push(Partition {
                number: 1,
                name: "Microsoft reserved partition".into(),
                type_guid: Some(GptType::Reserved.guid()),
                offset: MIB,
                size: ByteSize(16 * MIB),
                volume: None,
            });
        }
        Ok(())
    }

    fn apply_rpi3_gpt_hack(&mut self, disk: u32) -> Result<()> {
        match self.disk_mut(disk)?.style {
            PartitionStyle::Gpt => Ok(()),
            other => Err(Error::msg(format!("disk {disk} has a {} partition table, not GPT", other.name()))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn phone() -> SimStorage {
        SimStorage::new(vec![SimStorage::phone_disk(3)], vec!['C', 'D'])
    }

    #[test]
    fn the_phone_profile_is_full() {
        let disk = phone().disk(3).unwrap();
        assert_eq!(disk.partitions.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["DPP", "EFIESP", "MainOS", "Data"]);
        assert!(disk.available() < ByteSize::from_mb(4), "the phone should start with no free space");
        assert!(gaps(&disk).is_empty());
    }

    #[test]
    fn shrinking_data_makes_room_for_windows() {
        let mut storage = phone();
        let data = storage.disk(3).unwrap().partitions[3].clone();
        let err = storage.create_partition(3, GptType::Esp, "SYSTEM", Some(ByteSize::from_mb(100))).unwrap_err();
        assert!(err.to_string().contains("not enough free space"), "{err}");

        storage.resize_partition(3, data.number, data.size.saturating_sub(ByteSize::from_gb(16))).unwrap();
        let system = storage.create_partition(3, GptType::Esp, "SYSTEM", Some(ByteSize::from_mb(100))).unwrap();
        let msr = storage.create_partition(3, GptType::Reserved, "MSR", Some(ByteSize::from_mb(16))).unwrap();
        let windows = storage.create_partition(3, GptType::Basic, "Windows", None).unwrap();

        assert_eq!((system.number, msr.number, windows.number), (5, 6, 7));
        // 100 MB is not a whole number of sectors; the partition is rounded up to one.
        assert_eq!((system.size.0, system.size.0 % 512), (100_000_256, 0));
        assert!(system.offset < msr.offset && msr.offset < windows.offset);
        assert_eq!(system.offset % ALIGNMENT, 0);
        assert!(windows.size > ByteSize::from_gb(15) && windows.size < ByteSize::from_gb(16));

        let disk = storage.disk(3).unwrap();
        let mut spans: Vec<_> = disk.partitions.iter().map(|p| (p.offset, p.offset + p.size.0)).collect();
        spans.sort_unstable();
        assert!(spans.windows(2).all(|pair| pair[0].1 <= pair[1].0), "partitions overlap: {spans:?}");
        assert!(spans.last().unwrap().1 <= disk.size.0);
    }

    #[test]
    fn formatting_and_letters() {
        let mut storage = phone();
        storage.resize_partition(3, 4, ByteSize::from_gb(10)).unwrap();
        let windows = storage.create_partition(3, GptType::Basic, "Windows", None).unwrap();
        assert_eq!(windows.volume, None);

        assert_eq!(storage.assign_letter(3, windows.number).unwrap(), 'E');
        assert_eq!(storage.assign_letter(3, windows.number).unwrap(), 'E');
        assert_eq!(storage.assign_letter(3, 2).unwrap(), 'F');
        storage.format(3, windows.number, FileSystem::Ntfs, "Windows").unwrap();

        let after = storage.disk(3).unwrap();
        let formatted = after.partition(windows.number).unwrap();
        assert_eq!(formatted.root().as_deref(), Some("E:"));
        assert_eq!((formatted.label(), formatted.volume.as_ref().unwrap().file_system.as_str()), ("Windows", "NTFS"));

        storage.remove_letter(3, windows.number).unwrap();
        assert_eq!(storage.disk(3).unwrap().partition(windows.number).unwrap().root(), None);
    }

    #[test]
    fn a_blank_card_needs_a_layout_first() {
        let mut storage = SimStorage::new(vec![SimStorage::profile("blank:64GB", 5).unwrap()], vec![]);
        assert!(storage.create_partition(5, GptType::Basic, "SYSTEM", None).unwrap_err().to_string().contains("not GPT"));
        assert!(storage.apply_rpi3_gpt_hack(5).is_err());

        storage.clear(5, PartitionStyle::Gpt).unwrap();
        let system = storage.create_partition(5, GptType::Basic, "SYSTEM", Some(ByteSize::from_mb(100))).unwrap();
        let windows = storage.create_partition(5, GptType::Basic, "Windows", None).unwrap();
        assert_eq!((system.number, windows.number), (2, 3));
        storage.format(5, system.number, FileSystem::Fat32, "SYSTEM").unwrap();
        // 64 GB is more than Windows will format as FAT32.
        assert!(storage.format(5, windows.number, FileSystem::Fat32, "Windows").is_err());
        storage.apply_rpi3_gpt_hack(5).unwrap();
    }

    #[test]
    fn mistakes_are_errors() {
        let mut storage = phone();
        assert!(storage.disk(9).is_err());
        assert!(storage.remove_partition(3, 42).is_err());
        assert!(storage.resize_partition(3, 2, ByteSize::from_gb(1)).unwrap_err().to_string().contains("cannot grow"));
        assert!(SimStorage::profile("floppy", 1).is_err());
        storage.remove_partition(3, 3).unwrap();
        assert_eq!(storage.disk(3).unwrap().partitions.len(), 3);
    }
}
