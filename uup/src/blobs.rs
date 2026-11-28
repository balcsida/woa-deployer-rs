//! Writing a file that offers the contents of a folder by checksum.
//!
//! An image lists its files by the SHA-1 of their contents, and the imaging
//! tools look the contents up in a table at the end of an image file. Such a
//! file can be there for its contents alone and be handed to the tools as a
//! place to look. That is what is written here, in the WIM format: a
//! header, the file contents one after another, the table, and a short
//! description. Windows' library does not accept a file without an image, so
//! there is one: an empty folder.
//!
//! Windows' own library can make such a file from a folder too, but only
//! with administrator rights; writing it takes none.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, Read, Seek, Write};
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::hash::{Digest, Sha1};

const HEADER_LENGTH: u64 = 208;
/// Marks a part of the file that describes it rather than being file contents.
const FLAG_DESCRIPTION: u8 = 0x02;
/// The format version of an image file that is not in the solid format.
const VERSION: u32 = 0x0001_0d00;

/// What was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    /// Different contents stored; files with the same contents count once.
    pub contents: usize,
    pub bytes: u64,
}

/// Where some contents are in the file.
struct Entry {
    offset: u64,
    length: u64,
    flags: u8,
}

/// A point in time for the empty image, fixed so that the same folder
/// always gives the same file: 1 January 2020, in the units Windows counts in.
const TIMESTAMP: u64 = 132_223_104_000_000_000;

/// The description of an image that holds nothing but an empty folder.
fn empty_image() -> Vec<u8> {
    let mut image = Vec::new();
    // No access control lists: the length of this part, and a count of zero.
    image.extend(8u32.to_le_bytes());
    image.extend(0u32.to_le_bytes());
    // The folder itself.
    let start = image.len();
    image.extend(104u64.to_le_bytes()); // length of this entry
    image.extend(0x10u32.to_le_bytes()); // it is a folder
    image.extend((-1i32).to_le_bytes()); // with no access control list
    image.extend(120u64.to_le_bytes()); // where the list of what is in it starts
    image.extend([0u8; 16]);
    for _ in 0..3 {
        image.extend(TIMESTAMP.to_le_bytes()); // created, read, written
    }
    image.extend([0u8; 20]); // a folder has no contents
    image.extend([0u8; 12]);
    image.extend([0u8; 6]); // no further streams, no short name, no name
    image.resize(start + 104, 0);
    // The end of the list the folder is in, and of the list of what is in it.
    image.extend([0u8; 16]);
    image
}

/// Every file below `folder`, in a stable order.
fn files_below(folder: &Path, found: &mut Vec<PathBuf>) -> Result<()> {
    let listing = std::fs::read_dir(folder).map_err(|e| Error::io(format!("cannot read {}", folder.display()), e))?;
    let mut paths: Vec<PathBuf> = listing.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            files_below(&path, found)?;
        } else {
            found.push(path);
        }
    }
    Ok(())
}

/// The 24 bytes that say where a part of the file is: its length with a
/// flag in the top byte, its place, and its length once more.
fn location(offset: u64, length: u64, flags: u8) -> [u8; 24] {
    let mut bytes = [0u8; 24];
    bytes[..8].copy_from_slice(&length.to_le_bytes());
    bytes[7] = flags;
    bytes[8..16].copy_from_slice(&offset.to_le_bytes());
    bytes[16..].copy_from_slice(&length.to_le_bytes());
    bytes
}

/// Write `output`, offering the contents of every file below `folder`.
pub fn write(folder: &Path, output: &Path) -> Result<Summary> {
    let mut files = Vec::new();
    files_below(folder, &mut files)?;
    let failed = |e| Error::io(format!("cannot write {}", output.display()), e);
    let mut out = BufWriter::with_capacity(1024 * 1024, File::create(output).map_err(failed)?);
    out.write_all(&[0u8; HEADER_LENGTH as usize]).map_err(failed)?;

    // Contents are stored once each, however many files have them. Keeping
    // the table sorted makes the same folder always give the same file.
    let mut table: BTreeMap<[u8; 20], Entry> = BTreeMap::new();
    let mut position = HEADER_LENGTH;
    let mut buffer = vec![0u8; 1024 * 1024];
    for path in &files {
        let unreadable = |e| Error::io(format!("cannot read {}", path.display()), e);
        let mut file = File::open(path).map_err(unreadable)?;
        let (mut digest, mut length) = (Sha1::default(), 0u64);
        loop {
            let read = file.read(&mut buffer).map_err(unreadable)?;
            if read == 0 {
                break;
            }
            digest.update(&buffer[..read]);
            out.write_all(&buffer[..read]).map_err(failed)?;
            length += read as u64;
        }
        // An empty file has no contents to look up.
        if length == 0 {
            continue;
        }
        match table.entry(digest.bytes()) {
            std::collections::btree_map::Entry::Vacant(place) => {
                place.insert(Entry { offset: position, length, flags: 0 });
                position += length;
            }
            // Already stored: take this copy back out.
            std::collections::btree_map::Entry::Occupied(_) => {
                out.flush().map_err(failed)?;
                out.get_mut().set_len(position).map_err(failed)?;
                out.seek(std::io::SeekFrom::Start(position)).map_err(failed)?;
            }
        }
    }

    let bytes = position - HEADER_LENGTH;
    let contents = table.len();

    let image = empty_image();
    let mut digest = Sha1::default();
    digest.update(&image);
    out.write_all(&image).map_err(failed)?;
    table.insert(digest.bytes(), Entry { offset: position, length: image.len() as u64, flags: FLAG_DESCRIPTION });
    position += image.len() as u64;

    let table_offset = position;
    let mut identity = Sha1::default();
    for (hash, entry) in &table {
        let mut record = [0u8; 50];
        record[..24].copy_from_slice(&location(entry.offset, entry.length, entry.flags));
        record[24..26].copy_from_slice(&1u16.to_le_bytes()); // the part of a split file it is in
        record[26..30].copy_from_slice(&1u32.to_le_bytes()); // how many files have these contents
        record[30..].copy_from_slice(hash);
        identity.update(&record);
        out.write_all(&record).map_err(failed)?;
    }
    let table_length = table.len() as u64 * 50;
    let description_offset = table_offset + table_length;
    let (high, low) = (TIMESTAMP >> 32, TIMESTAMP & 0xffff_ffff);
    let time = format!("<HIGHPART>0x{high:08X}</HIGHPART><LOWPART>0x{low:08X}</LOWPART>");
    let text = format!(
        "<WIM><TOTALBYTES>{description_offset}</TOTALBYTES><IMAGE INDEX=\"1\"><DIRCOUNT>0</DIRCOUNT><FILECOUNT>0</FILECOUNT>\
         <TOTALBYTES>0</TOTALBYTES><HARDLINKBYTES>0</HARDLINKBYTES><CREATIONTIME>{time}</CREATIONTIME>\
         <LASTMODIFICATIONTIME>{time}</LASTMODIFICATIONTIME><NAME>Contents</NAME></IMAGE></WIM>"
    );
    let description: Vec<u8> = std::iter::once(0xfeff).chain(text.encode_utf16()).flat_map(u16::to_le_bytes).collect();
    out.write_all(&description).map_err(failed)?;

    let mut header = [0u8; HEADER_LENGTH as usize];
    header[..8].copy_from_slice(b"MSWIM\0\0\0");
    header[8..12].copy_from_slice(&(HEADER_LENGTH as u32).to_le_bytes());
    header[12..16].copy_from_slice(&VERSION.to_le_bytes());
    // Flags and chunk size stay zero: nothing is compressed.
    // Every image file has an identity; derive it from what the file offers.
    header[24..40].copy_from_slice(&identity.bytes()[..16]);
    header[40..42].copy_from_slice(&1u16.to_le_bytes()); // part 1
    header[42..44].copy_from_slice(&1u16.to_le_bytes()); // of 1
    header[44..48].copy_from_slice(&1u32.to_le_bytes()); // one image, the empty one
    header[48..72].copy_from_slice(&location(table_offset, table_length, FLAG_DESCRIPTION));
    header[72..96].copy_from_slice(&location(description_offset, description.len() as u64, FLAG_DESCRIPTION));
    out.seek(std::io::SeekFrom::Start(0)).map_err(failed)?;
    out.write_all(&header).map_err(failed)?;
    out.flush().map_err(failed)?;
    Ok(Summary { contents, bytes })
}

/// The checksums a file made by [`write`] offers, with place and length;
/// the empty image is left out.
#[cfg(test)]
fn read_table(path: &Path) -> Vec<([u8; 20], u64, u64)> {
    let file = std::fs::read(path).unwrap();
    let number = |at: usize| u64::from_le_bytes(file[at..at + 8].try_into().unwrap());
    let (length, offset) = (number(48) & 0x00ff_ffff_ffff_ffff, number(56));
    file[offset as usize..(offset + length) as usize]
        .as_chunks::<50>()
        .0
        .iter()
        .filter(|record| record[7] & FLAG_DESCRIPTION == 0)
        .map(|record| {
            let field = |at: usize| u64::from_le_bytes(record[at..at + 8].try_into().unwrap());
            (record[30..50].try_into().unwrap(), field(8), field(16))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha1(data: &[u8]) -> [u8; 20] {
        let mut digest = Sha1::default();
        digest.update(data);
        digest.bytes()
    }

    #[test]
    fn contents_are_stored_once_and_found_by_checksum() {
        let folder = std::env::temp_dir().join(format!("uup-blobs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(folder.join("tree").join("deep").join("er")).unwrap();
        let big: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
        let tree = folder.join("tree");
        std::fs::write(tree.join("a.txt"), "the first file").unwrap();
        std::fs::write(tree.join("deep").join("big.bin"), &big).unwrap();
        std::fs::write(tree.join("deep").join("er").join("same as a.txt"), "the first file").unwrap();
        std::fs::write(tree.join("deep").join("empty"), "").unwrap();

        let output = folder.join("contents.wim");
        let summary = write(&tree, &output).unwrap();
        assert_eq!(summary, Summary { contents: 2, bytes: 14 + 3_000_000 });

        let file = std::fs::read(&output).unwrap();
        assert_eq!(&file[..8], b"MSWIM\0\0\0");
        // Header, the contents, the empty image, a table of three entries, the description.
        let description = String::from_utf16_lossy(
            &file[208 + 3_000_014 + 128 + 150..].as_chunks::<2>().0.iter().map(|pair| u16::from_le_bytes(*pair)).collect::<Vec<_>>(),
        );
        assert!(
            description.starts_with("\u{feff}<WIM><TOTALBYTES>3000500</TOTALBYTES><IMAGE INDEX=\"1\">") && description.ends_with("</WIM>"),
            "{description}"
        );
        let table = read_table(&output);
        assert_eq!(table.len(), 2);
        for (hash, offset, length) in table {
            let stored = &file[offset as usize..(offset + length) as usize];
            assert_eq!(sha1(stored), hash, "what is stored is what the table promises");
            assert!(stored == b"the first file" || stored == big.as_slice());
        }
        // The same folder gives the same file, byte for byte.
        let again = folder.join("again.wim");
        write(&tree, &again).unwrap();
        assert_eq!(std::fs::read(&again).unwrap(), file);

        assert!(write(&folder.join("nowhere"), &folder.join("x.wim")).is_err());
        std::fs::remove_dir_all(folder).unwrap();
    }
}
