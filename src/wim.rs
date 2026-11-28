//! The list of images inside a `.wim` or `.esd` file.
//!
//! A Windows image file usually holds several editions, and the deployment
//! needs the number of one of them. The list is kept as XML at a place the
//! file header points to, so it can be read without starting DISM (which
//! needs administrator rights even to look).

use std::fmt;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::error::{Error, Result};
use crate::size::ByteSize;

/// The processor an image is built for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Architecture {
    X86,
    X64,
    Arm,
    Arm64,
    Other(u32),
}

impl Architecture {
    /// From the number Windows uses for a processor architecture.
    pub fn from_code(code: u32) -> Architecture {
        match code {
            0 => Architecture::X86,
            5 => Architecture::Arm,
            9 => Architecture::X64,
            12 => Architecture::Arm64,
            other => Architecture::Other(other),
        }
    }
}

impl fmt::Display for Architecture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Architecture::X86 => f.write_str("x86"),
            Architecture::X64 => f.write_str("x64"),
            Architecture::Arm => f.write_str("ARM"),
            Architecture::Arm64 => f.write_str("ARM64"),
            Architecture::Other(code) => write!(f, "architecture {code}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    /// The number DISM knows the image by, starting at 1.
    pub index: u32,
    pub name: String,
    /// Present when the image holds a Windows installation.
    pub architecture: Option<Architecture>,
    pub build: Option<u32>,
    /// Size of the files once applied.
    pub size: Option<ByteSize>,
}

impl Image {
    /// One line for a list: `2: Windows 10 Pro (ARM64, build 19041, 9.8 GB)`.
    pub fn label(&self) -> String {
        let mut details = Vec::new();
        if let Some(architecture) = self.architecture {
            details.push(architecture.to_string());
        }
        if let Some(build) = self.build {
            details.push(format!("build {build}"));
        }
        if let Some(size) = self.size {
            details.push(size.to_string());
        }
        let name = if self.name.is_empty() { "(unnamed)" } else { &self.name };
        if details.is_empty() { format!("{}: {name}", self.index) } else { format!("{}: {name} ({})", self.index, details.join(", ")) }
    }
}

const MAGIC: &[u8; 8] = b"MSWIM\0\0\0";
/// The header up to and including the entry that locates the XML.
const HEADER_LENGTH: usize = 96;
const XML_ENTRY: usize = 72;
const FLAG_COMPRESSED: u8 = 0x04;
/// Far more than any real image list; guards against a corrupt header.
const MAX_XML: u64 = 64 * 1024 * 1024;

/// Where the image list is: `(offset, length)` in bytes.
fn locate_xml(header: &[u8]) -> Result<(u64, u64)> {
    if header.len() < HEADER_LENGTH || &header[..8] != MAGIC {
        return Err(Error::msg("it is not a Windows image (.wim or .esd) file"));
    }
    let number = |at: usize| u64::from_le_bytes(header[at..at + 8].try_into().expect("eight bytes"));
    // Seven bytes of length, then one of flags.
    let length = number(XML_ENTRY) & 0x00ff_ffff_ffff_ffff;
    let flags = header[XML_ENTRY + 7];
    let offset = number(XML_ENTRY + 8);
    if length == 0 {
        return Err(Error::msg("it has no image list (is it one of the later parts of a split image?)"));
    }
    if flags & FLAG_COMPRESSED != 0 || length > MAX_XML {
        return Err(Error::msg("its image list is stored in a way this tool cannot read"));
    }
    Ok((offset, length))
}

fn child<'a, 'input>(node: roxmltree::Node<'a, 'input>, name: &str) -> Option<roxmltree::Node<'a, 'input>> {
    node.children().find(|child| child.has_tag_name(name))
}

fn text_of(node: roxmltree::Node, name: &str) -> Option<String> {
    child(node, name).and_then(|child| child.text()).map(|text| text.trim().to_string())
}

/// Parse the image list: XML in UTF-16, as stored in the file.
pub fn parse_xml(bytes: &[u8]) -> Result<Vec<Image>> {
    let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
    let text = String::from_utf16_lossy(&units);
    let document = roxmltree::Document::parse(text.trim_start_matches('\u{feff}'))
        .map_err(|e| Error::msg(format!("its image list is damaged: {e}")))?;
    let mut images = Vec::new();
    for node in document.root_element().children().filter(|node| node.has_tag_name("IMAGE")) {
        let Some(index) = node.attribute("INDEX").and_then(|index| index.trim().parse::<u32>().ok()) else { continue };
        let windows = child(node, "WINDOWS");
        let name = text_of(node, "DISPLAYNAME").filter(|name| !name.is_empty()).or_else(|| text_of(node, "NAME")).unwrap_or_default();
        images.push(Image {
            index,
            name,
            architecture: windows.and_then(|windows| text_of(windows, "ARCH")?.parse().ok()).map(Architecture::from_code),
            build: windows.and_then(|windows| text_of(child(windows, "VERSION")?, "BUILD")?.parse().ok()),
            size: text_of(node, "TOTALBYTES").and_then(|bytes| bytes.parse().ok()).map(ByteSize),
        });
    }
    images.sort_by_key(|image| image.index);
    if images.is_empty() {
        return Err(Error::msg("it contains no images"));
    }
    Ok(images)
}

/// The images in the file at `path`.
pub fn images(path: &Path) -> Result<Vec<Image>> {
    let read = || -> Result<Vec<Image>> {
        let failed = |e| Error::io("it cannot be read", e);
        let mut file = File::open(path).map_err(failed)?;
        let mut header = [0u8; HEADER_LENGTH];
        let got = file.read(&mut header).map_err(failed)?;
        let (offset, length) = locate_xml(&header[..got])?;
        let mut xml = vec![0u8; length as usize];
        file.seek(SeekFrom::Start(offset)).map_err(failed)?;
        file.read_exact(&mut xml).map_err(|_| Error::msg("it is incomplete: the image list is cut off"))?;
        parse_xml(&xml)
    };
    read().map_err(|error| Error::msg(format!("cannot list the images in {}: {}", path.display(), error.message())))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn utf16(text: &str) -> Vec<u8> {
        std::iter::once(0xfeff).chain(text.encode_utf16()).flat_map(u16::to_le_bytes).collect()
    }

    /// A file with a real header and image list and no image data.
    pub(crate) fn build_wim(xml: &str, flags: u8) -> Vec<u8> {
        let xml = utf16(xml);
        let mut file = vec![0u8; 208];
        file[..8].copy_from_slice(MAGIC);
        file[8..12].copy_from_slice(&208u32.to_le_bytes());
        let mut entry = (xml.len() as u64).to_le_bytes();
        entry[7] = flags;
        file[72..80].copy_from_slice(&entry);
        file[80..88].copy_from_slice(&208u64.to_le_bytes());
        file[88..96].copy_from_slice(&(xml.len() as u64).to_le_bytes());
        file.extend(xml);
        file
    }

    pub(crate) const TWO_EDITIONS: &str = "<WIM><TOTALBYTES>5000</TOTALBYTES>\
        <IMAGE INDEX=\"2\"><TOTALBYTES>9800000000</TOTALBYTES><WINDOWS><ARCH>12</ARCH><EDITIONID>Professional</EDITIONID>\
        <VERSION><MAJOR>10</MAJOR><MINOR>0</MINOR><BUILD>19041</BUILD></VERSION></WINDOWS>\
        <NAME>Windows 10 Pro</NAME><DESCRIPTION>Windows 10 Pro</DESCRIPTION></IMAGE>\
        <IMAGE INDEX=\"1\"><TOTALBYTES>9500000000</TOTALBYTES><WINDOWS><ARCH>9</ARCH>\
        <VERSION><BUILD>19041</BUILD></VERSION></WINDOWS><NAME>Windows 10 Home</NAME><DISPLAYNAME>Windows 10 Home (display)</DISPLAYNAME></IMAGE>\
        </WIM>";

    fn scratch(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("woa-deployer-wim-{name}-{}.wim", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn images_are_listed_in_order_with_their_details() {
        let path = scratch("two", &build_wim(TWO_EDITIONS, 0x02));
        let found = images(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].label(), "1: Windows 10 Home (display) (x64, build 19041, 9.5 GB)");
        assert_eq!(found[1].label(), "2: Windows 10 Pro (ARM64, build 19041, 9.8 GB)");
        assert_eq!(found[1].architecture, Some(Architecture::Arm64));
    }

    #[test]
    fn an_image_that_is_not_a_windows_has_a_plain_label() {
        let found = parse_xml(&utf16("<WIM><IMAGE INDEX=\"1\"><NAME>test</NAME></IMAGE><IMAGE INDEX=\"2\"/></WIM>")).unwrap();
        assert_eq!(found[0].label(), "1: test");
        assert_eq!(found[1].label(), "2: (unnamed)");
        assert_eq!((found[0].architecture, found[0].build, found[0].size), (None, None, None));
    }

    #[test]
    fn files_that_cannot_be_read_say_why() {
        let message = |name: &str, bytes: &[u8]| {
            let path = scratch(name, bytes);
            let message = images(&path).unwrap_err().to_string();
            std::fs::remove_file(&path).unwrap();
            message
        };
        assert!(
            message(
                "zip",
                b"PK\x03\x04 this is some other kind of file, long enough to hold a header ........................................"
            )
            .contains("not a Windows image")
        );
        assert!(message("short", b"MSWIM").contains("not a Windows image"));
        assert!(message("packed", &build_wim(TWO_EDITIONS, 0x06)).contains("cannot read"));
        assert!(message("empty", &build_wim("<WIM></WIM>", 0x02)).contains("contains no images"));
        assert!(message("broken", &build_wim("<WIM><IMAGE", 0x02)).contains("damaged"));

        let mut cut = build_wim(TWO_EDITIONS, 0x02);
        cut.truncate(300);
        assert!(message("cut", &cut).contains("cut off"));
        let mut none = build_wim("", 0x02);
        none.truncate(208);
        none[72..79].fill(0);
        assert!(message("none", &none).contains("no image list"));

        let missing = images(Path::new(r"C:\no\such\install.wim")).unwrap_err().to_string();
        assert!(missing.contains(r"C:\no\such\install.wim") && missing.contains("cannot be read"), "{missing}");
    }
}
