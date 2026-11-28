//! Where fetched Windows images are kept, which catalog is asked for them,
//! and where its answers are kept.
//!
//! The command line and the window fetch images the same way and into the
//! same places, so that either can continue what the other started, and
//! neither asks the catalog what the other was told already.

use std::path::PathBuf;
use std::time::Duration;

/// The folder this program keeps its own things in.
fn data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("woa-deployer")
}

/// Where fetched builds are kept unless the user says otherwise.
pub fn default_dir() -> PathBuf {
    data_dir().join("Images")
}

/// The file the catalog's answers are kept in (see [`uup::Cache`]).
pub fn catalog_cache() -> PathBuf {
    data_dir().join("catalog.json")
}

/// How old a list of builds may be and still be shown without asking the
/// catalog: new builds appear every few weeks, not every few hours.
pub const BUILDS_KEPT: Duration = Duration::from_secs(24 * 3600);
/// The same for someone who asks for the list outright. Asking again within
/// minutes brings nothing new and wears on the catalog's patience.
pub const BUILDS_ASKED_AGAIN: Duration = Duration::from_secs(10 * 60);

/// The day a moment falls on (in UTC), as `2026-11-13`, from seconds since 1970.
pub fn day(seconds: u64) -> String {
    // Days are counted from 1 March of the year 0, which puts the leap day
    // at the end of a year and makes the arithmetic regular.
    let days = (seconds / 86_400) as i64 + 719_468;
    let (era, day_of_era) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// How long ago something was, for a length of time in seconds: `5 minutes ago`.
pub fn ago(seconds: u64) -> String {
    let count = |number: u64, unit: &str| format!("{number} {unit}{} ago", if number == 1 { "" } else { "s" });
    match seconds {
        0..=89 => "a moment ago".to_string(),
        90..=5399 => count((seconds + 30) / 60, "minute"),
        5400..=172_799 => count((seconds + 1800) / 3600, "hour"),
        _ => count(seconds / 86_400, "day"),
    }
}

/// The name of the folder that a build in one language and edition gets.
/// Each has its own, so the files of two builds never mix.
pub fn folder_name(id: &str, language: &str, edition: &str) -> String {
    format!("{}_{}_{}", id.trim(), language.trim(), edition.trim()).to_lowercase()
}

/// The folder of one fetched build, and what is where in it.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub root: PathBuf,
}

impl Layout {
    pub fn new(root: impl Into<PathBuf>) -> Layout {
        Layout { root: root.into() }
    }

    /// The files of the build as they were downloaded.
    pub fn files(&self) -> PathBuf {
        self.root.join("files")
    }

    /// The packages of the build, unpacked. They are kept so that making the
    /// image again need not unpack them again.
    pub fn references(&self) -> PathBuf {
        self.root.join("references")
    }

    /// The image of Windows.
    pub fn image(&self) -> PathBuf {
        self.root.join("install.wim")
    }

    /// The recovery environment, which `ApplyWindowsImage` puts in place
    /// when it finds it beside the image.
    pub fn recovery(&self) -> PathBuf {
        self.root.join("winre.wim")
    }
}

/// The file the list of ready-made disc images is kept in (see [`crate::isos`]).
pub fn iso_list_copy() -> PathBuf {
    data_dir().join("isos.md")
}

/// Where the list of ready-made disc images is read from: the source of
/// the page [`crate::isos::PAGE`], unless the environment variable
/// `WOA_DEPLOYER_ISO_LIST` names another address with a list in that form.
pub fn iso_list_address() -> String {
    std::env::var("WOA_DEPLOYER_ISO_LIST")
        .ok()
        .map(|address| address.trim().to_string())
        .filter(|address| !address.is_empty())
        .unwrap_or_else(|| crate::isos::SOURCE.to_string())
}

/// The folders a disc image that a browser downloads is looked for in:
/// where browsers put what they download, and `beside`, where images are kept.
pub fn download_folders(beside: &std::path::Path) -> Vec<PathBuf> {
    crate::iso::downloads_dir().into_iter().chain([beside.to_path_buf()]).collect()
}

/// The catalog that is asked which builds and files exist: UUP dump's,
/// unless the environment variable `WOA_DEPLOYER_CATALOG` names another
/// address that speaks the same interface. Whatever the catalog says, files
/// are only ever downloaded from Microsoft's servers.
pub fn catalog_endpoint() -> String {
    std::env::var("WOA_DEPLOYER_CATALOG")
        .ok()
        .map(|address| address.trim().to_string())
        .filter(|address| !address.is_empty())
        .unwrap_or_else(|| uup::catalog::UUP_DUMP.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_build_has_a_folder_of_its_own() {
        assert_eq!(
            folder_name(" 14A71780-0e53-4d34-a7a0-7a5b9eba8d63 ", "en-GB", "PROFESSIONAL"),
            "14a71780-0e53-4d34-a7a0-7a5b9eba8d63_en-gb_professional"
        );
        let layout = Layout::new(r"D:\Images\build");
        assert_eq!(layout.files(), PathBuf::from(r"D:\Images\build\files"));
        assert_eq!(layout.references(), PathBuf::from(r"D:\Images\build\references"));
        assert_eq!(layout.image(), PathBuf::from(r"D:\Images\build\install.wim"));
        assert_eq!(layout.recovery(), PathBuf::from(r"D:\Images\build\winre.wim"));
        assert!(default_dir().ends_with(r"woa-deployer\Images"));
        assert!(catalog_cache().ends_with(r"woa-deployer\catalog.json"));
    }

    #[test]
    fn moments_are_put_in_words() {
        assert_eq!(
            (day(0), day(86_399), day(951_782_400), day(1_709_251_199), day(1_794_592_871)),
            (
                "1970-01-01".to_string(),
                "1970-01-01".to_string(),
                "2000-02-29".to_string(),
                "2024-02-29".to_string(),
                "2026-11-13".to_string()
            )
        );
        let said: Vec<String> = [0, 89, 90, 600, 5399, 5400, 86_400, 172_799, 172_800, 30 * 86_400].into_iter().map(ago).collect();
        assert_eq!(
            said,
            [
                "a moment ago",
                "a moment ago",
                "2 minutes ago",
                "10 minutes ago",
                "90 minutes ago",
                "2 hours ago",
                "24 hours ago",
                "48 hours ago",
                "2 days ago",
                "30 days ago"
            ]
        );
    }
}
