//! A small ZIP reader: enough to unpack release assets and source archives.
//!
//! Supports stored and deflated entries and the ZIP64 extensions. Encrypted
//! or otherwise compressed entries are reported, not guessed at.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

use miniz_oxide::inflate::stream::{InflateState, inflate};
use miniz_oxide::{DataFormat, MZFlush, MZStatus};

use crate::error::{Error, Result};

const EOCD_SIGNATURE: u32 = 0x0605_4b50;
const ZIP64_LOCATOR_SIGNATURE: u32 = 0x0706_4b50;
const ZIP64_EOCD_SIGNATURE: u32 = 0x0606_4b50;
const CENTRAL_SIGNATURE: u32 = 0x0201_4b50;
const LOCAL_SIGNATURE: u32 = 0x0403_4b50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Path inside the archive, with `/` separators.
    pub name: String,
    pub size: u64,
    method: u16,
    encrypted: bool,
    crc32: u32,
    compressed_size: u64,
    header_offset: u64,
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        self.name.ends_with('/')
    }
}

pub struct Archive<R> {
    reader: R,
    entries: Vec<Entry>,
}

fn corrupt(what: &str) -> Error {
    Error::msg(format!("the archive is damaged or not a ZIP file ({what})"))
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("slice of four bytes"))
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().expect("slice of eight bytes"))
}

impl Archive<BufReader<File>> {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).map_err(|e| Error::io(format!("cannot open {}", path.display()), e))?;
        Archive::new(BufReader::new(file))
    }
}

impl<R: Read + Seek> Archive<R> {
    pub fn new(mut reader: R) -> Result<Self> {
        let io = |e| Error::io("cannot read the archive", e);
        let length = reader.seek(SeekFrom::End(0)).map_err(io)?;

        // The end-of-central-directory record is at the very end, before an
        // optional comment of at most 64 KiB.
        let tail_length = length.min(22 + 65_535);
        let mut tail = vec![0u8; tail_length as usize];
        reader.seek(SeekFrom::Start(length - tail_length)).map_err(io)?;
        reader.read_exact(&mut tail).map_err(io)?;
        let eocd = (0..tail.len().saturating_sub(21))
            .rev()
            .find(|at| u32_at(&tail, *at) == EOCD_SIGNATURE)
            .ok_or_else(|| corrupt("no end record"))?;
        let mut count = u64::from(u16_at(&tail, eocd + 10));
        let mut directory_size = u64::from(u32_at(&tail, eocd + 12));
        let mut directory_offset = u64::from(u32_at(&tail, eocd + 16));

        if count == 0xFFFF || directory_size == 0xFFFF_FFFF || directory_offset == 0xFFFF_FFFF {
            let locator = eocd.checked_sub(20).filter(|at| u32_at(&tail, *at) == ZIP64_LOCATOR_SIGNATURE);
            let locator = locator.ok_or_else(|| corrupt("ZIP64 locator missing"))?;
            let mut record = [0u8; 56];
            reader.seek(SeekFrom::Start(u64_at(&tail, locator + 8))).map_err(io)?;
            reader.read_exact(&mut record).map_err(|_| corrupt("ZIP64 end record missing"))?;
            if u32_at(&record, 0) != ZIP64_EOCD_SIGNATURE {
                return Err(corrupt("ZIP64 end record missing"));
            }
            count = u64_at(&record, 32);
            directory_size = u64_at(&record, 40);
            directory_offset = u64_at(&record, 48);
        }
        if directory_offset.checked_add(directory_size).is_none_or(|end| end > length) {
            return Err(corrupt("directory outside the file"));
        }

        let mut directory = vec![0u8; directory_size as usize];
        reader.seek(SeekFrom::Start(directory_offset)).map_err(io)?;
        reader.read_exact(&mut directory).map_err(io)?;

        let mut entries = Vec::new();
        let mut at = 0usize;
        for _ in 0..count {
            if at + 46 > directory.len() || u32_at(&directory, at) != CENTRAL_SIGNATURE {
                return Err(corrupt("bad directory entry"));
            }
            let flags = u16_at(&directory, at + 8);
            let name_length = u16_at(&directory, at + 28) as usize;
            let extra_length = u16_at(&directory, at + 30) as usize;
            let comment_length = u16_at(&directory, at + 32) as usize;
            let end = at + 46 + name_length + extra_length + comment_length;
            if end > directory.len() {
                return Err(corrupt("truncated directory entry"));
            }
            let mut entry = Entry {
                name: String::from_utf8_lossy(&directory[at + 46..at + 46 + name_length]).replace('\\', "/"),
                size: u64::from(u32_at(&directory, at + 24)),
                method: u16_at(&directory, at + 10),
                encrypted: flags & 1 != 0,
                crc32: u32_at(&directory, at + 16),
                compressed_size: u64::from(u32_at(&directory, at + 20)),
                header_offset: u64::from(u32_at(&directory, at + 42)),
            };
            apply_zip64_extra(&mut entry, &directory[at + 46 + name_length..at + 46 + name_length + extra_length])?;
            entries.push(entry);
            at = end;
        }
        Ok(Archive { reader, entries })
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Decompress one entry into `output`, verifying its size and checksum.
    pub fn extract(&mut self, index: usize, output: &mut dyn Write) -> Result<()> {
        let entry = self.entries[index].clone();
        let io = |e| Error::io(format!("cannot read '{}' from the archive", entry.name), e);
        if entry.encrypted {
            return Err(Error::msg(format!("'{}' is encrypted, which is not supported", entry.name)));
        }
        let mut header = [0u8; 30];
        self.reader.seek(SeekFrom::Start(entry.header_offset)).map_err(io)?;
        self.reader.read_exact(&mut header).map_err(io)?;
        if u32_at(&header, 0) != LOCAL_SIGNATURE {
            return Err(corrupt("bad entry header"));
        }
        let skip = i64::from(u16_at(&header, 26)) + i64::from(u16_at(&header, 28));
        self.reader.seek(SeekFrom::Current(skip)).map_err(io)?;

        let mut source = (&mut self.reader).take(entry.compressed_size);
        let mut crc = Crc32::new();
        let mut written = 0u64;
        let mut emit = |chunk: &[u8]| -> Result<()> {
            crc.update(chunk);
            written += chunk.len() as u64;
            output.write_all(chunk).map_err(|e| Error::io(format!("cannot write '{}'", entry.name), e))
        };
        match entry.method {
            0 => {
                let mut buffer = vec![0u8; 64 * 1024];
                loop {
                    let read = source.read(&mut buffer).map_err(io)?;
                    if read == 0 {
                        break;
                    }
                    emit(&buffer[..read])?;
                }
            }
            8 => inflate_stream(&mut source, &mut emit, &entry.name)?,
            other => {
                return Err(Error::msg(format!("'{}' uses compression method {other}, which is not supported", entry.name)));
            }
        }
        if written != entry.size || crc.finish() != entry.crc32 {
            return Err(corrupt(&format!("'{}' does not match its checksum", entry.name)));
        }
        Ok(())
    }

    /// Unpack file entries into `destination`.
    ///
    /// With `strip_single_root`, an archive whose files all sit inside one
    /// top-level folder is unpacked without that folder. Source archives from
    /// GitHub and most release packages are laid out that way.
    pub fn unpack(&mut self, destination: &Path, strip_single_root: bool, progress: &mut dyn FnMut(usize, usize)) -> Result<usize> {
        let root = if strip_single_root { self.single_root() } else { None };
        let prefix = root.as_deref().unwrap_or("");
        let selected: Vec<(usize, PathBuf)> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| !entry.is_dir())
            .map(|(index, entry)| Ok((index, destination.join(safe_relative(&entry.name[prefix.len()..])?))))
            .collect::<Result<_>>()?;

        std::fs::create_dir_all(destination).map_err(|e| Error::io(format!("cannot create {}", destination.display()), e))?;
        let total = selected.len();
        for (done, (index, target)) in selected.into_iter().enumerate() {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|e| Error::io(format!("cannot create {}", parent.display()), e))?;
            }
            let mut file = File::create(&target).map_err(|e| Error::io(format!("cannot create {}", target.display()), e))?;
            self.extract(index, &mut file)?;
            progress(done + 1, total);
        }
        Ok(total)
    }

    /// The top-level folder (with trailing `/`) that contains every file of
    /// the archive, if there is one.
    fn single_root(&self) -> Option<String> {
        let mut files = self.entries.iter().filter(|entry| !entry.is_dir());
        let first = files.next()?;
        let root = &first.name[..first.name.find('/')? + 1];
        files.all(|entry| entry.name.starts_with(root)).then(|| root.to_string())
    }
}

fn apply_zip64_extra(entry: &mut Entry, mut extra: &[u8]) -> Result<()> {
    while extra.len() >= 4 {
        let (id, length) = (u16_at(extra, 0), u16_at(extra, 2) as usize);
        let body = extra.get(4..4 + length).ok_or_else(|| corrupt("bad extra field"))?;
        if id == 0x0001 {
            let mut values = body.as_chunks::<8>().0.iter().map(|chunk| u64::from_le_bytes(*chunk));
            let mut next = || values.next().ok_or_else(|| corrupt("short ZIP64 field"));
            if entry.size == 0xFFFF_FFFF {
                entry.size = next()?;
            }
            if entry.compressed_size == 0xFFFF_FFFF {
                entry.compressed_size = next()?;
            }
            if entry.header_offset == 0xFFFF_FFFF {
                entry.header_offset = next()?;
            }
        }
        extra = &extra[4 + length..];
    }
    Ok(())
}

/// Turn an archive path into a relative path that cannot escape the
/// destination folder.
fn safe_relative(name: &str) -> Result<PathBuf> {
    let path = Path::new(name);
    let safe = !name.is_empty()
        && !name.contains(':')
        && path.components().all(|component| matches!(component, Component::Normal(_) | Component::CurDir));
    if safe { Ok(path.components().collect()) } else { Err(Error::msg(format!("the archive contains an unsafe path: '{name}'"))) }
}

fn inflate_stream(source: &mut dyn Read, emit: &mut dyn FnMut(&[u8]) -> Result<()>, name: &str) -> Result<()> {
    let damaged = || corrupt(&format!("'{name}' cannot be decompressed"));
    let mut state = InflateState::new_boxed(DataFormat::Raw);
    let mut input = vec![0u8; 64 * 1024];
    let mut output = vec![0u8; 128 * 1024];
    let (mut start, mut end) = (0usize, 0usize);
    let mut exhausted = false;
    loop {
        if start == end && !exhausted {
            end = source.read(&mut input).map_err(|e| Error::io(format!("cannot read '{name}' from the archive"), e))?;
            start = 0;
            exhausted = end == 0;
        }
        let flush = if exhausted { MZFlush::Finish } else { MZFlush::None };
        let result = inflate(&mut state, &input[start..end], &mut output, flush);
        start += result.bytes_consumed;
        emit(&output[..result.bytes_written])?;
        // Making no progress is expected only when the input buffer is empty
        // and more can still be read; anything else means a damaged stream.
        let stalled = result.bytes_consumed == 0 && result.bytes_written == 0;
        match result.status {
            Ok(MZStatus::StreamEnd) => return Ok(()),
            Ok(_) | Err(miniz_oxide::MZError::Buf) if !(stalled && (exhausted || start < end)) => {}
            _ => return Err(damaged()),
        }
    }
}

/// CRC-32 as used by ZIP (polynomial 0xEDB88320).
struct Crc32(u32);

const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut n = 0;
    while n < 256 {
        let mut value = n as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 != 0 { 0xEDB8_8320 ^ (value >> 1) } else { value >> 1 };
            bit += 1;
        }
        table[n] = value;
        n += 1;
    }
    table
};

impl Crc32 {
    fn new() -> Self {
        Crc32(!0)
    }

    fn update(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = CRC_TABLE[((self.0 ^ u32::from(*byte)) & 0xFF) as usize] ^ (self.0 >> 8);
        }
    }

    fn finish(&self) -> u32 {
        !self.0
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Cursor;

    /// Build a ZIP in memory. Entries whose name ends in `/` are directories;
    /// `deflate` chooses the compression method for the rest.
    pub(crate) fn build_zip(entries: &[(&str, &[u8])], deflate: bool) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, data) in entries {
            let mut crc = Crc32::new();
            crc.update(data);
            let (method, body) =
                if deflate && !data.is_empty() { (8u16, miniz_oxide::deflate::compress_to_vec(data, 6)) } else { (0u16, data.to_vec()) };
            let offset = out.len() as u32;
            let fields = |out: &mut Vec<u8>| {
                out.extend_from_slice(&0u16.to_le_bytes()); // flags
                out.extend_from_slice(&method.to_le_bytes());
                out.extend_from_slice(&[0; 4]); // time, date
                out.extend_from_slice(&crc.finish().to_le_bytes());
                out.extend_from_slice(&(body.len() as u32).to_le_bytes());
                out.extend_from_slice(&(data.len() as u32).to_le_bytes());
                out.extend_from_slice(&(name.len() as u16).to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes()); // extra length
            };
            out.extend_from_slice(&LOCAL_SIGNATURE.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            fields(&mut out);
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&body);

            central.extend_from_slice(&CENTRAL_SIGNATURE.to_le_bytes());
            central.extend_from_slice(&[20, 0, 20, 0]);
            fields(&mut central);
            central.extend_from_slice(&[0; 10]); // comment length, disk number, internal and external attributes
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name.as_bytes());
        }
        let directory_offset = out.len() as u32;
        out.extend_from_slice(&central);
        out.extend_from_slice(&EOCD_SIGNATURE.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(central.len() as u32).to_le_bytes());
        out.extend_from_slice(&directory_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("woa-deployer-zip-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn tree(dir: &Path) -> Vec<String> {
        fn walk(dir: &Path, base: &Path, found: &mut Vec<String>) {
            for item in std::fs::read_dir(dir).unwrap() {
                let path = item.unwrap().path();
                if path.is_dir() {
                    walk(&path, base, found);
                } else {
                    found.push(path.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/"));
                }
            }
        }
        let mut found = Vec::new();
        walk(dir, dir, &mut found);
        found.sort();
        found
    }

    #[test]
    fn crc32_matches_the_standard_check_value() {
        let mut crc = Crc32::new();
        crc.update(b"123456789");
        assert_eq!(crc.finish(), 0xCBF4_3926);
    }

    #[test]
    fn stored_and_deflated_entries_round_trip() {
        let large: Vec<u8> = (0..300_000u32).flat_map(|n| (n % 251).to_le_bytes()).collect();
        for deflate in [false, true] {
            let zip = build_zip(&[("a.txt", b"hello"), ("dir/", b""), ("dir/big.bin", &large), ("empty", b"")], deflate);
            let mut archive = Archive::new(Cursor::new(zip)).unwrap();
            assert_eq!(archive.entries().iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["a.txt", "dir/", "dir/big.bin", "empty"]);
            let mut out = Vec::new();
            archive.extract(2, &mut out).unwrap();
            assert_eq!(out, large, "deflate={deflate}");
            let mut out = Vec::new();
            archive.extract(0, &mut out).unwrap();
            assert_eq!(out, b"hello");
        }
    }

    #[test]
    fn a_single_root_folder_is_stripped_only_when_asked() {
        let zip = build_zip(
            &[
                ("Feed-master/", b""),
                ("Feed-master/Deployments.xml", b"<x/>"),
                ("Feed-master/Devices/", b""),
                ("Feed-master/Devices/Main.txt", b"Main { }"),
            ],
            true,
        );

        let stripped = scratch("stripped");
        assert_eq!(Archive::new(Cursor::new(zip.clone())).unwrap().unpack(&stripped, true, &mut |_, _| {}).unwrap(), 2);
        assert_eq!(tree(&stripped), ["Deployments.xml", "Devices/Main.txt"]);

        let kept = scratch("kept");
        Archive::new(Cursor::new(zip)).unwrap().unpack(&kept, false, &mut |_, _| {}).unwrap();
        assert_eq!(tree(&kept), ["Feed-master/Deployments.xml", "Feed-master/Devices/Main.txt"]);

        for dir in [stripped, kept] {
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn only_a_folder_holding_everything_counts_as_the_root() {
        let unpacked = |name: &str, entries: &[(&str, &[u8])]| {
            let dir = scratch(name);
            Archive::new(Cursor::new(build_zip(entries, false))).unwrap().unpack(&dir, true, &mut |_, _| {}).unwrap();
            let found = tree(&dir);
            std::fs::remove_dir_all(dir).unwrap();
            found
        };
        // Two top-level folders: nothing is stripped.
        assert_eq!(
            unpacked("two", &[("ARM/", b""), ("ARM/a.efi", b"a"), ("ARM64/", b""), ("ARM64/b.efi", b"b")]),
            ["ARM/a.efi", "ARM64/b.efi"]
        );
        // The folder need not have an entry of its own.
        assert_eq!(
            unpacked("implied", &[("Loader/ARM/BootShim.efi", b"x"), ("Loader/readme.txt", b"y")]),
            ["ARM/BootShim.efi", "readme.txt"]
        );
        // A loose file next to the folder means there is no single root, and nothing is lost.
        assert_eq!(
            unpacked("mixed", &[("ELF/", b""), ("ELF/UEFI.elf", b"\x7fELF"), ("readme.txt", b"hi")]),
            ["ELF/UEFI.elf", "readme.txt"]
        );
        // Folders that merely share a prefix are different folders.
        assert_eq!(unpacked("prefix", &[("ARM/a.efi", b"a"), ("ARM64/b.efi", b"b")]), ["ARM/a.efi", "ARM64/b.efi"]);
    }

    #[test]
    fn hostile_and_broken_archives_are_refused() {
        for name in ["../escape.txt", "/absolute.txt", "C:/windows.txt", "a/../../b.txt"] {
            let zip = build_zip(&[(name, b"x")], false);
            let dir = scratch("unsafe");
            let err = Archive::new(Cursor::new(zip)).unwrap().unpack(&dir, false, &mut |_, _| {}).unwrap_err();
            assert!(err.to_string().contains("unsafe path"), "{name}: {err}");
            assert!(!dir.exists(), "nothing may be written for {name}");
        }

        assert!(Archive::new(Cursor::new(b"this is not a zip file at all".to_vec())).is_err());

        let mut zip = build_zip(&[("a.txt", b"hello world")], false);
        let payload = zip.windows(5).position(|w| w == b"hello").unwrap();
        zip[payload] ^= 0xFF;
        let mut archive = Archive::new(Cursor::new(zip)).unwrap();
        assert!(archive.extract(0, &mut Vec::new()).unwrap_err().to_string().contains("checksum"));
    }
}
