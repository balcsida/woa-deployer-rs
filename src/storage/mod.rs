//! Disks, partitions and volumes as the deployment functions see them.

pub mod sim;
#[cfg(windows)]
pub mod windows;

use std::fmt;
use std::str::FromStr;

use crate::error::{Error, Result};
use crate::size::ByteSize;

/// A GUID in its usual mixed-endian layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

impl Guid {
    pub const fn new(data1: u32, data2: u16, data3: u16, data4: [u8; 8]) -> Self {
        Guid { data1, data2, data3, data4 }
    }
}

impl fmt::Display for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let d = &self.data4;
        write!(
            f,
            "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            self.data1, self.data2, self.data3, d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]
        )
    }
}

impl FromStr for Guid {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        let bad = || Error::msg(format!("'{text}' is not a GUID"));
        let hex: String = text.trim().trim_matches(|c| c == '{' || c == '}').replace('-', "");
        if hex.len() != 32 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(bad());
        }
        let byte = |i: usize| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(|_| bad());
        let mut data4 = [0u8; 8];
        for (i, slot) in data4.iter_mut().enumerate() {
            *slot = byte(8 + i)?;
        }
        Ok(Guid {
            data1: u32::from_str_radix(&hex[0..8], 16).map_err(|_| bad())?,
            data2: u16::from_str_radix(&hex[8..12], 16).map_err(|_| bad())?,
            data3: u16::from_str_radix(&hex[12..16], 16).map_err(|_| bad())?,
            data4,
        })
    }
}

/// The partition types scripts can name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GptType {
    Esp,
    Basic,
    Reserved,
    Recovery,
}

impl GptType {
    pub const ALL: [GptType; 4] = [GptType::Esp, GptType::Basic, GptType::Reserved, GptType::Recovery];

    pub const fn guid(self) -> Guid {
        match self {
            GptType::Esp => Guid::new(0xC12A7328, 0xF81F, 0x11D2, [0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B]),
            GptType::Basic => Guid::new(0xEBD0A0A2, 0xB9E5, 0x4433, [0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7]),
            GptType::Reserved => Guid::new(0xE3C9E316, 0x0B5C, 0x4DB8, [0x81, 0x7D, 0xF9, 0x2D, 0xF0, 0x02, 0x15, 0xAE]),
            GptType::Recovery => Guid::new(0xDE94BBA4, 0x06D1, 0x4D40, [0xA1, 0x6A, 0xBF, 0xD5, 0x01, 0x79, 0xD6, 0xAC]),
        }
    }

    /// The name scripts use (`"Esp"`, `"Basic"`, ...), case-insensitively.
    pub fn from_code(code: &str) -> Result<GptType> {
        GptType::ALL
            .into_iter()
            .find(|ty| ty.code().eq_ignore_ascii_case(code.trim()))
            .ok_or_else(|| Error::msg(format!("unknown partition type '{code}'; use Esp, Basic, Reserved or Recovery")))
    }

    pub fn from_guid(guid: Guid) -> Option<GptType> {
        GptType::ALL.into_iter().find(|ty| ty.guid() == guid)
    }

    pub const fn code(self) -> &'static str {
        match self {
            GptType::Esp => "Esp",
            GptType::Basic => "Basic",
            GptType::Reserved => "Reserved",
            GptType::Recovery => "Recovery",
        }
    }
}

/// Short human name for a partition type GUID.
pub fn type_name(guid: Guid) -> String {
    match GptType::from_guid(guid) {
        Some(GptType::Esp) => "EFI system".into(),
        Some(GptType::Basic) => "Basic data".into(),
        Some(GptType::Reserved) => "Microsoft reserved".into(),
        Some(GptType::Recovery) => "Recovery".into(),
        None => guid.to_string(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartitionStyle {
    Raw,
    Mbr,
    Gpt,
}

impl PartitionStyle {
    pub fn from_code(code: &str) -> Result<PartitionStyle> {
        match code.trim().to_ascii_uppercase().as_str() {
            "GPT" => Ok(PartitionStyle::Gpt),
            "MBR" => Ok(PartitionStyle::Mbr),
            "RAW" => Ok(PartitionStyle::Raw),
            _ => Err(Error::msg(format!("unknown partition layout '{code}'; use GPT or MBR"))),
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            PartitionStyle::Raw => "RAW",
            PartitionStyle::Mbr => "MBR",
            PartitionStyle::Gpt => "GPT",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileSystem {
    Ntfs,
    Fat,
    Fat32,
}

impl FileSystem {
    pub fn from_code(code: &str) -> Result<FileSystem> {
        match code.trim().to_ascii_uppercase().as_str() {
            "NTFS" => Ok(FileSystem::Ntfs),
            "FAT" => Ok(FileSystem::Fat),
            "FAT32" => Ok(FileSystem::Fat32),
            _ => Err(Error::msg(format!("unknown file system '{code}'; use Ntfs, Fat32 or Fat"))),
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            FileSystem::Ntfs => "NTFS",
            FileSystem::Fat => "FAT",
            FileSystem::Fat32 => "FAT32",
        }
    }

    /// Whether this file system can carry `label`.
    ///
    /// Checked before formatting because Windows formats first and labels
    /// second: with a label it cannot set, the volume ends up erased and the
    /// operation reported as failed.
    pub fn check_label(self, label: &str) -> Result<()> {
        let (limit, forbidden) = match self {
            FileSystem::Ntfs => (32, "\""),
            FileSystem::Fat | FileSystem::Fat32 => (11, "\"*?.,;:/\\|+=<>[]"),
        };
        if label.chars().count() > limit {
            return Err(Error::msg(format!("the label '{label}' is too long for {}: at most {limit} characters", self.name())));
        }
        if let Some(bad) = label.chars().find(|c| c.is_control() || forbidden.contains(*c)) {
            return Err(Error::msg(format!("the label '{label}' contains {bad:?}, which {} does not allow", self.name())));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Volume {
    pub label: String,
    /// `"NTFS"`, `"FAT32"`, ... or empty when the volume is not formatted.
    pub file_system: String,
    pub size: ByteSize,
    pub letter: Option<char>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Partition {
    pub number: u32,
    /// GPT partition name; empty on MBR disks.
    pub name: String,
    pub type_guid: Option<Guid>,
    pub offset: u64,
    pub size: ByteSize,
    pub volume: Option<Volume>,
}

impl Partition {
    /// `E:` when the partition is mounted on a drive letter.
    pub fn root(&self) -> Option<String> {
        self.volume.as_ref().and_then(|volume| volume.letter).map(|letter| format!("{letter}:"))
    }

    pub fn label(&self) -> &str {
        self.volume.as_ref().map(|volume| volume.label.as_str()).unwrap_or("")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Disk {
    pub number: u32,
    pub friendly_name: String,
    pub size: ByteSize,
    pub sector_size: u32,
    pub style: PartitionStyle,
    /// Hosts the running Windows installation. Never a deployment target.
    pub is_system: bool,
    pub removable: bool,
    pub partitions: Vec<Partition>,
}

/// Shortfall that is still accepted as "enough space", because partition
/// table overhead and alignment make exact figures unreachable.
const SPACE_TOLERANCE: ByteSize = ByteSize::from_mb(200);

impl Disk {
    pub fn allocated(&self) -> ByteSize {
        ByteSize(self.partitions.iter().map(|p| p.size.0).sum())
    }

    /// Space not covered by any partition.
    pub fn available(&self) -> ByteSize {
        self.size.saturating_sub(self.allocated())
    }

    pub fn has_enough_space(&self, required: ByteSize) -> bool {
        self.available() >= required || self.available().abs_diff(required) <= SPACE_TOLERANCE
    }

    pub fn partition(&self, number: u32) -> Option<&Partition> {
        self.partitions.iter().find(|p| p.number == number)
    }

    /// Resolve a descriptor the way the original does: by number, then by
    /// volume label, then by partition name.
    ///
    /// Unlike the original, an empty label or name matches nothing: a
    /// descriptor for a partition that has since been removed must not fall
    /// back to whichever unlabelled volume happens to come first.
    pub fn find(&self, descriptor: &Descriptor) -> Option<&Partition> {
        let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
        let given = |field: &Option<String>| field.clone().filter(|text| !text.is_empty());
        descriptor
            .number
            .and_then(|number| self.partition(number))
            .or_else(|| {
                let label = given(&descriptor.label)?;
                self.partitions.iter().find(|p| same(p.label(), &label))
            })
            .or_else(|| {
                let name = given(&descriptor.name)?;
                self.partitions.iter().find(|p| same(&p.name, &name))
            })
    }
}

/// How scripts refer to a partition: `Disk=3, Name='EFIESP'`.
///
/// Functions that create partitions return the full form
/// `Disk=3, Name='SYSTEM', Label='', Number=5`.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Descriptor {
    pub disk: u32,
    pub number: Option<u32>,
    pub label: Option<String>,
    pub name: Option<String>,
}

impl Descriptor {
    pub fn of(disk: u32, partition: &Partition) -> Descriptor {
        Descriptor { disk, number: Some(partition.number), label: Some(partition.label().to_string()), name: Some(partition.name.clone()) }
    }
}

impl fmt::Display for Descriptor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Disk={}", self.disk)?;
        if let Some(name) = &self.name {
            write!(f, ", Name='{name}'")?;
        }
        if let Some(label) = &self.label {
            write!(f, ", Label='{label}'")?;
        }
        if let Some(number) = self.number {
            write!(f, ", Number={number}")?;
        }
        Ok(())
    }
}

impl FromStr for Descriptor {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        let bad = |why: &str| {
            Error::msg(format!("'{text}' is not a partition descriptor ({why}); expected something like Disk=3, Name='EFIESP'"))
        };
        let mut descriptor = Descriptor::default();
        let mut disk = None;
        let mut rest = text.trim();
        while !rest.is_empty() {
            let (key, after) = rest.split_once('=').ok_or_else(|| bad("'=' is missing"))?;
            let after = after.trim_start();
            let (value, remainder) = if let Some(quoted) = after.strip_prefix('\'') {
                let end = quoted.find('\'').ok_or_else(|| bad("a quote is not closed"))?;
                (&quoted[..end], &quoted[end + 1..])
            } else {
                let end = after.find(',').unwrap_or(after.len());
                (after[..end].trim(), &after[end..])
            };
            let number = || value.parse::<u32>().map_err(|_| bad("a number is expected"));
            match key.trim().to_ascii_lowercase().as_str() {
                "disk" => disk = Some(number()?),
                "number" => descriptor.number = Some(number()?),
                "label" => descriptor.label = Some(value.to_string()),
                "name" => descriptor.name = Some(value.to_string()),
                other => return Err(bad(&format!("unknown field '{other}'"))),
            }
            rest = remainder.trim_start();
            match rest.strip_prefix(',') {
                Some(next) => rest = next.trim_start(),
                None if rest.is_empty() => {}
                None => return Err(bad("fields must be separated by commas")),
            }
        }
        descriptor.disk = disk.ok_or_else(|| bad("the Disk field is missing"))?;
        Ok(descriptor)
    }
}

/// Partitions start on 1 MiB boundaries, as Windows places them.
pub(crate) const ALIGNMENT: u64 = 1 << 20;

/// Free regions between `usable_start` and `usable_end` as `(start, length)`,
/// in ascending order, each starting on an aligned boundary.
pub(crate) fn free_regions(partitions: &[Partition], usable_start: u64, usable_end: u64) -> Vec<(u64, u64)> {
    let mut occupied: Vec<(u64, u64)> = partitions.iter().map(|p| (p.offset, p.offset + p.size.0)).collect();
    occupied.sort_unstable();
    let mut regions = Vec::new();
    let mut cursor = usable_start;
    for (start, end) in occupied.into_iter().chain([(usable_end, usable_end)]) {
        let aligned = cursor.div_ceil(ALIGNMENT) * ALIGNMENT;
        let limit = start.min(usable_end);
        if limit > aligned {
            regions.push((aligned, limit - aligned));
        }
        cursor = cursor.max(end);
    }
    regions
}

/// Where a new partition goes, as `(offset, length)`: the first free region
/// that holds `size`, or all of the largest region when no size is given.
/// Dry runs and real runs both place partitions with this, so a dry run shows
/// the layout a real run produces.
pub(crate) fn place(disk: u32, name: &str, regions: &[(u64, u64)], size: Option<ByteSize>, sector: u64) -> Result<(u64, u64)> {
    let largest = regions.iter().map(|region| region.1).max().unwrap_or(0);
    match size {
        Some(size) => {
            let length = size.0.div_ceil(sector) * sector;
            let region = regions.iter().find(|region| region.1 >= length).ok_or_else(|| {
                Error::msg(format!(
                    "not enough free space on disk {disk} for a {size} partition: the largest free region is {}",
                    ByteSize(largest)
                ))
            })?;
            Ok((region.0, length))
        }
        None => {
            let region = regions
                .iter()
                .max_by_key(|region| region.1)
                .filter(|region| region.1 >= ALIGNMENT)
                .ok_or_else(|| Error::msg(format!("there is no free space left on disk {disk} for partition '{name}'")))?;
            Ok((region.0, region.1 / sector * sector))
        }
    }
}

/// Whether a sector is the boot sector of a FAT volume with 512-byte sectors.
pub(crate) fn is_fat_boot_sector(sector: &[u8; 512]) -> bool {
    let signed = sector[510] == 0x55 && sector[511] == 0xAA;
    let bytes_per_sector = u16::from_le_bytes([sector[11], sector[12]]);
    signed && bytes_per_sector == 512 && (&sector[82..87] == b"FAT32" || &sector[54..57] == b"FAT")
}

/// The first sector of a disk, changed so that firmware which cannot read a
/// partition table sees the whole disk as one FAT volume (a "superfloppy").
///
/// The Raspberry Pi 3 boot firmware is such a reader. The FAT partition's
/// BIOS parameter block (bytes 11 to 86 of its boot sector) is copied into
/// the same place in sector 0, with the count of reserved sectors raised by
/// the partition's starting sector, so that the file allocation tables are
/// found where they really are. The partition table further on in the sector
/// is left alone.
pub(crate) fn superfloppy_sector(first: &[u8; 512], boot: &[u8; 512], start_sector: u64) -> Result<[u8; 512]> {
    let reserved = u64::from(u16::from_le_bytes([boot[14], boot[15]])) + start_sector;
    let reserved = u16::try_from(reserved).map_err(|_| {
        Error::msg(format!("the FAT partition starts at sector {start_sector}, too far into the disk for the firmware to reach"))
    })?;
    let mut sector = *first;
    sector[11..87].copy_from_slice(&boot[11..87]);
    sector[14..16].copy_from_slice(&reserved.to_le_bytes());
    Ok(sector)
}

/// Everything the deployment functions ask of the disks.
///
/// Partitions are addressed by disk number and partition number.
pub trait Storage {
    /// Whether the operations that change disks are available at all.
    fn can_modify(&self) -> bool {
        true
    }

    fn disks(&mut self) -> Result<Vec<Disk>>;

    fn disk(&mut self, number: u32) -> Result<Disk> {
        self.disks()?.into_iter().find(|disk| disk.number == number).ok_or_else(|| Error::msg(format!("there is no disk {number}")))
    }

    /// Create a partition in free space; `size` of `None` takes all of it.
    fn create_partition(&mut self, disk: u32, ty: GptType, name: &str, size: Option<ByteSize>) -> Result<Partition>;
    fn remove_partition(&mut self, disk: u32, partition: u32) -> Result<()>;
    fn set_partition_type(&mut self, disk: u32, partition: u32, ty: GptType) -> Result<()>;
    fn resize_partition(&mut self, disk: u32, partition: u32, size: ByteSize) -> Result<()>;
    fn format(&mut self, disk: u32, partition: u32, file_system: FileSystem, label: &str) -> Result<()>;
    /// Mount the partition on a free drive letter and return it.
    fn assign_letter(&mut self, disk: u32, partition: u32) -> Result<char>;
    fn remove_letter(&mut self, disk: u32, partition: u32) -> Result<()>;
    /// Wipe the disk and start an empty partition table of the given style.
    fn clear(&mut self, disk: u32, style: PartitionStyle) -> Result<()>;
    /// Make a GPT disk bootable by the Raspberry Pi 3 firmware.
    fn apply_rpi3_gpt_hack(&mut self, disk: u32) -> Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_superfloppy_sector_points_at_the_fat_partition() {
        let mut boot = [0u8; 512];
        boot[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
        boot[11..13].copy_from_slice(&512u16.to_le_bytes());
        boot[13] = 8; // sectors per cluster
        boot[14..16].copy_from_slice(&32u16.to_le_bytes()); // reserved sectors
        boot[82..90].copy_from_slice(b"FAT32   ");
        boot[510..512].copy_from_slice(&[0x55, 0xAA]);
        assert!(is_fat_boot_sector(&boot));

        let mut protective = [0u8; 512];
        protective[0..11].fill(0x11);
        protective[440..512].fill(0xEE); // disk signature, partition table, boot signature
        let patched = superfloppy_sector(&protective, &boot, 2048).unwrap();

        assert_eq!(&patched[..11], &protective[..11], "the start of the sector is kept");
        assert_eq!(&patched[87..], &protective[87..], "everything after the parameter block is kept");
        assert_eq!(u16::from_le_bytes([patched[14], patched[15]]), 32 + 2048, "reserved sectors now span the gap");
        assert_eq!((patched[13], &patched[82..87]), (8, &b"FAT32"[..]), "the rest of the block is copied");

        // The reserved-sector count is 16 bits wide.
        assert!(superfloppy_sector(&protective, &boot, 70_000).is_err());
        assert!(!is_fat_boot_sector(&protective));
        boot[82..87].copy_from_slice(b"NTFS ");
        assert!(!is_fat_boot_sector(&boot));
    }

    #[test]
    fn free_regions_and_placement() {
        const MIB: u64 = 1 << 20;
        let part = |offset: u64, size: u64| Partition {
            number: 1,
            name: String::new(),
            type_guid: None,
            offset,
            size: ByteSize(size),
            volume: None,
        };
        // 1 MiB..17 MiB taken, then a gap, then 100 MiB..200 MiB taken, then free to 1000 MiB.
        let partitions = [part(100 * MIB, 100 * MIB), part(MIB, 16 * MIB)];
        let regions = free_regions(&partitions, MIB, 1000 * MIB);
        assert_eq!(regions, [(17 * MIB, 83 * MIB), (200 * MIB, 800 * MIB)]);

        assert_eq!(place(1, "a", &regions, Some(ByteSize(50 * MIB)), 512).unwrap(), (17 * MIB, 50 * MIB));
        assert_eq!(place(1, "a", &regions, Some(ByteSize(90 * MIB)), 512).unwrap(), (200 * MIB, 90 * MIB));
        assert_eq!(place(1, "a", &regions, None, 512).unwrap(), (200 * MIB, 800 * MIB));
        assert_eq!(place(1, "a", &regions, Some(ByteSize(1000)), 512).unwrap(), (17 * MIB, 1024), "sizes round up to whole sectors");
        assert!(
            place(1, "a", &regions, Some(ByteSize(900 * MIB)), 512).unwrap_err().to_string().contains("largest free region is 838.86 MB")
        );
        assert!(place(1, "a", &[], None, 512).is_err());

        // A partition that does not end on a boundary pushes the next start up to one.
        let ragged = [part(MIB, 100_000_256)];
        assert_eq!(free_regions(&ragged, MIB, 500 * MIB)[0].0, 97 * MIB);
    }

    #[test]
    fn labels_are_checked_against_the_file_system() {
        assert!(FileSystem::Fat32.check_label("SYSTEM").is_ok());
        assert!(FileSystem::Fat32.check_label("").is_ok());
        assert!(FileSystem::Fat32.check_label("ELEVENCHARS").is_ok());
        assert!(FileSystem::Fat32.check_label("TWELVE CHARS").unwrap_err().to_string().contains("at most 11"));
        assert!(FileSystem::Fat32.check_label("A.B").unwrap_err().to_string().contains("'.'"));
        assert!(FileSystem::Ntfs.check_label("A.B, with more room").is_ok());
        assert!(FileSystem::Ntfs.check_label(&"x".repeat(33)).is_err());
        assert!(FileSystem::Ntfs.check_label("say \"hi\"").is_err());
    }

    #[test]
    fn guid_round_trip_and_known_types() {
        let esp: Guid = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B".parse().unwrap();
        assert_eq!(esp, GptType::Esp.guid());
        assert_eq!(esp.to_string(), "c12a7328-f81f-11d2-ba4b-00a0c93ec93b");
        assert_eq!("{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}".parse::<Guid>().unwrap(), GptType::Basic.guid());
        assert_eq!(GptType::from_code("esp").unwrap(), GptType::Esp);
        assert!(GptType::from_code("Swap").is_err());
        assert!("not-a-guid".parse::<Guid>().is_err());
    }

    #[test]
    fn descriptors_parse_and_print() {
        let d: Descriptor = "Disk=3, Name='EFIESP'".parse().unwrap();
        assert_eq!(d, Descriptor { disk: 3, name: Some("EFIESP".into()), ..Default::default() });

        let full: Descriptor = "Disk=3, Name='SYSTEM', Label='', Number=5".parse().unwrap();
        assert_eq!((full.number, full.label.as_deref()), (Some(5), Some("")));
        assert_eq!(full.to_string(), "Disk=3, Name='SYSTEM', Label='', Number=5");
        assert_eq!(full.to_string().parse::<Descriptor>().unwrap(), full);

        let labelled: Descriptor = "disk = 1 , label = 'My, Data'".parse().unwrap();
        assert_eq!(labelled.label.as_deref(), Some("My, Data"));

        for bad in ["Name='x'", "Disk=x", "Disk=1 Name='x'", "Disk=1, Colour='red'", "Disk=1, Name='x"] {
            assert!(bad.parse::<Descriptor>().is_err(), "{bad:?} should be rejected");
        }
    }

    fn partition(number: u32, name: &str, gb: u64, label: Option<&str>) -> Partition {
        Partition {
            number,
            name: name.into(),
            type_guid: Some(GptType::Basic.guid()),
            offset: 0,
            size: ByteSize::from_gb(gb),
            volume: label.map(|label| Volume {
                label: label.into(),
                file_system: "NTFS".into(),
                size: ByteSize::from_gb(gb),
                letter: None,
            }),
        }
    }

    fn disk() -> Disk {
        Disk {
            number: 3,
            friendly_name: "Test".into(),
            size: ByteSize::from_gb(32),
            sector_size: 512,
            style: PartitionStyle::Gpt,
            is_system: false,
            removable: true,
            partitions: vec![partition(1, "EFIESP", 1, Some("ESP")), partition(2, "Data", 20, Some("Data")), partition(3, "Raw", 1, None)],
        }
    }

    #[test]
    fn lookup_prefers_number_then_label_then_name() {
        let disk = disk();
        let find = |text: &str| disk.find(&text.parse().unwrap()).map(|p| p.number);
        assert_eq!(find("Disk=3, Name='efiesp'"), Some(1));
        assert_eq!(find("Disk=3, Label='data'"), Some(2));
        assert_eq!(find("Disk=3, Name='EFIESP', Label='Data', Number=3"), Some(3));
        assert_eq!(find("Disk=3, Name='EFIESP', Label='Data'"), Some(2));
        assert_eq!(find("Disk=3, Name='Windows'"), None);
        // Empty fields match nothing, least of all an unformatted partition.
        assert_eq!(find("Disk=3, Label=''"), None);
        assert_eq!(find("Disk=3, Name='', Label='', Number=9"), None);
    }

    #[test]
    fn space_accounting_has_a_tolerance() {
        let disk = disk();
        assert_eq!(disk.allocated(), ByteSize::from_gb(22));
        assert_eq!(disk.available(), ByteSize::from_gb(10));
        assert!(disk.has_enough_space(ByteSize::from_gb(10)));
        assert!(disk.has_enough_space(ByteSize(10_150_000_000)));
        assert!(!disk.has_enough_space(ByteSize::from_gb(11)));
    }
}
