//! What each file of a build is for.
//!
//! A build does not come as one image. One file describes the edition (which
//! files it has, with their checksums) and many others hold the file
//! contents; some of those are compressed archives that have to be unpacked
//! first. Updates released since come along as separate packages.

/// The part a file plays in making an image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Describes the edition. Its images are the setup files, the recovery
    /// environment and, third, Windows itself, whose file contents live in
    /// the other files.
    Edition,
    /// Holds file contents that the edition refers to.
    Contents,
    /// A package of file contents that has to be unpacked before use.
    Package,
    /// An update to install on top of the image.
    Update,
    /// Nothing an image is made of: descriptions of the build, apps that
    /// are installed separately, and the like.
    Other,
}

/// The role of a file, told from its name the way UUP dump's converter does.
pub fn role(name: &str) -> Role {
    let name = name.to_ascii_lowercase();
    let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
    let is_update = name.starts_with("ssu-") || (name.starts_with("windows") && name.contains("-kb"));
    match extension {
        _ if name.ends_with(".xml.cab") || name.contains("aggregatedmetadata") => Role::Other,
        "msu" | "psf" => Role::Update,
        "cab" | "wim" if is_update => Role::Update,
        // Packages the converter leaves out: they are not part of the image.
        "cab" if name.contains("retaildemo") || name.contains("holographic-desktop-fod") => Role::Other,
        "cab" => Role::Package,
        "esd" if name.contains("-package") || name.starts_with("microsoft") => Role::Contents,
        "esd" => Role::Edition,
        _ => Role::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Names from a real Windows 10 build, one of each kind.
    #[test]
    fn files_are_told_apart_by_name() {
        let cases = [
            ("professional_en-gb.esd", Role::Edition),
            ("core_sr-latn-rs.esd", Role::Edition),
            ("Microsoft-Windows-Client-Desktop-Required-Package.ESD", Role::Contents),
            ("Microsoft-Windows-Client-LanguagePack-Package_en-gb-arm64-en-gb.esd", Role::Contents),
            ("Microsoft.ModernApps.Client.All.esd", Role::Contents),
            ("Microsoft-Windows-Notepad-FoD-Package-arm64.cab", Role::Package),
            ("OpenSSH-Client-Package-arm64.cab", Role::Package),
            ("Microsoft-Windows-RetailDemo-OfflineContent-Content-Package-arm64.cab", Role::Other),
            ("SSU-19041.7838-arm64.cab", Role::Update),
            ("Windows10.0-KB5136493-arm64.cab", Role::Update),
            ("windows10.0-kb5015684-arm64.cab", Role::Update),
            ("Windows11.0-KB5050009-arm64.msu", Role::Update),
            ("Windows11.0-KB5050009-arm64.psf", Role::Update),
            ("14a71780.AggregatedMetadata.cab", Role::Other),
            ("DesktopTargetCompDB_Neutral.xml.cab", Role::Other),
            ("Microsoft.WindowsStore_8wekyb3d8bbwe.msixbundle", Role::Other),
        ];
        for (name, expected) in cases {
            assert_eq!(role(name), expected, "{name}");
        }
    }
}
