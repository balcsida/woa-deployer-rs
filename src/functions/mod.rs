//! The functions deployment scripts can call.

pub mod context;
mod disk;
#[cfg(test)]
mod examples;
mod files;
mod system;
mod web;

use crate::error::{Error, Pos, Result};
use crate::script::check::{Arity, Catalog};
use crate::script::interp::Host;
use crate::script::value::Value;

pub use context::{Context, Mode, ProcessOutput, Reporter, Shell, Tool};

pub struct Param {
    pub name: &'static str,
    /// Shown in the function list: `string`, `integer`, `size`, ...
    pub kind: &'static str,
    pub optional: bool,
}

const fn required(name: &'static str, kind: &'static str) -> Param {
    Param { name, kind, optional: false }
}

const fn optional(name: &'static str, kind: &'static str) -> Param {
    Param { name, kind, optional: true }
}

pub struct Function {
    pub name: &'static str,
    pub params: &'static [Param],
    /// What the function returns, or an empty string.
    pub returns: &'static str,
    pub summary: &'static str,
    run: fn(&mut Context, &Args) -> Result<Value>,
}

impl Function {
    pub fn arity(&self) -> Arity {
        Arity { min: self.params.iter().filter(|p| !p.optional).count(), max: self.params.len() }
    }

    /// `Name(first, second, [third])`
    pub fn signature(&self) -> String {
        let params: Vec<String> = self
            .params
            .iter()
            .map(|p| if p.optional { format!("[{}: {}]", p.name, p.kind) } else { format!("{}: {}", p.name, p.kind) })
            .collect();
        let returns = if self.returns.is_empty() { String::new() } else { format!(" -> {}", self.returns) };
        format!("{}({}){returns}", self.name, params.join(", "))
    }
}

/// The arguments of one call, with conversions that name the parameter when
/// they fail.
pub struct Args<'a> {
    function: &'static Function,
    values: &'a [Value],
}

impl Args<'_> {
    fn wrong(&self, index: usize, error: Error) -> Error {
        Error::msg(format!("argument {} ({}) of {}: {}", index + 1, self.function.params[index].name, self.function.name, error.message()))
    }

    pub fn value(&self, index: usize) -> Option<&Value> {
        self.values.get(index)
    }

    pub fn string(&self, index: usize) -> Result<String> {
        match &self.values[index] {
            Value::Unit => Err(self.wrong(index, Error::msg("expected a string but got nothing"))),
            other => Ok(other.to_string()),
        }
    }

    pub fn optional_string(&self, index: usize) -> Result<Option<String>> {
        if index < self.values.len() { self.string(index).map(Some) } else { Ok(None) }
    }

    pub fn integer(&self, index: usize) -> Result<i64> {
        self.values[index].to_int().map_err(|e| self.wrong(index, e))
    }

    /// A disk number.
    pub fn disk(&self, index: usize) -> Result<u32> {
        let number = self.integer(index)?;
        u32::try_from(number).map_err(|_| self.wrong(index, Error::msg(format!("{number} is not a disk number"))))
    }
}

pub static FUNCTIONS: &[Function] = &[
    Function {
        name: "AllocateSpace",
        params: &[required("partition", "descriptor"), required("size", "size")],
        returns: "",
        summary: "Shrink the partition until the disk has the given amount of free space.",
        run: disk::allocate_space,
    },
    Function {
        name: "ApplyRpi3GptHack",
        params: &[required("disk", "integer")],
        returns: "",
        summary: "Make a GPT disk bootable by the Raspberry Pi 3 firmware.",
        run: disk::apply_rpi3_gpt_hack,
    },
    Function {
        name: "ApplyWindowsImage",
        params: &[required("image", "path"), required("index", "integer"), required("target", "path")],
        returns: "",
        summary: "Apply one image of a .wim file to a volume (DISM /Apply-Image).",
        run: system::apply_windows_image,
    },
    Function {
        name: "AzureDevOpsArtifact",
        params: &[
            required("organization", "string"),
            required("project", "string"),
            required("definition", "integer"),
            required("artifact", "string"),
        ],
        returns: "url",
        summary: "Download URL of an artifact of the latest build of an Azure DevOps pipeline.",
        run: web::azure_devops_artifact,
    },
    Function {
        name: "BcdEdit",
        params: &[required("store", "path"), required("arguments", "string")],
        returns: "",
        summary: "Run bcdedit on a BCD store. A failing command is reported but does not stop the script.",
        run: system::bcd_edit,
    },
    Function {
        name: "BcdEditCreate",
        params: &[required("store", "path"), required("id", "string"), required("arguments", "string")],
        returns: "",
        summary: "Create a BCD entry unless one with that id already exists.",
        run: system::bcd_edit_create,
    },
    Function {
        name: "Copy",
        params: &[required("source", "path"), required("destination", "path")],
        returns: "",
        summary: "Copy a file. A destination ending in '\\' is a folder to copy into.",
        run: files::copy,
    },
    Function {
        name: "CopyDirectory",
        params: &[required("source", "path"), required("destination", "path")],
        returns: "",
        summary: "Copy the contents of a folder into another, creating it if needed.",
        run: files::copy_directory,
    },
    Function {
        name: "CreateGptPartition",
        params: &[required("disk", "integer"), required("type", "string"), optional("name", "string"), optional("size", "size")],
        returns: "descriptor",
        summary: "Create a partition of type Esp, Basic, Reserved or Recovery. Without a size, or with \"*\", it takes all free space.",
        run: disk::create_gpt_partition,
    },
    Function {
        name: "DisplayMarkdown",
        params: &[required("file", "path")],
        returns: "",
        summary: "Show a Markdown file to the user.",
        run: files::display_markdown,
    },
    Function {
        name: "Fail",
        params: &[required("reason", "string")],
        returns: "",
        summary: "Stop the script with a message.",
        run: system::fail,
    },
    Function {
        name: "Format",
        params: &[required("partition", "descriptor"), required("fileSystem", "string"), optional("label", "string")],
        returns: "",
        summary: "Format a partition as Ntfs, Fat32 or Fat.",
        run: disk::format,
    },
    Function {
        name: "GetDiskSize",
        params: &[required("disk", "integer")],
        returns: "size",
        summary: "Space on the disk that is not covered by any partition.",
        run: disk::get_disk_size,
    },
    Function {
        name: "GetPartitionRoot",
        params: &[required("partition", "descriptor")],
        returns: "path",
        summary: "Drive of a partition, such as E:, mounting it on a free letter if needed.",
        run: disk::get_partition_root,
    },
    Function {
        name: "GitHub",
        params: &[required("owner", "string"), required("repository", "string"), optional("branchOrCommit", "string")],
        returns: "url",
        summary: "URL of the source archive of a GitHub repository (default branch name: master).",
        run: web::github,
    },
    Function {
        name: "GitHubLatestReleaseAsset",
        params: &[required("owner", "string"), required("repository", "string"), required("asset", "pattern")],
        returns: "url",
        summary: "Download URL of the first asset of the newest release whose name matches the regular expression.",
        run: web::github_latest_release_asset,
    },
    Function {
        name: "InjectDrivers",
        params: &[required("windows", "path"), required("drivers", "path")],
        returns: "",
        summary: "Add drivers from a folder, or a single .inf file, to an offline Windows (DISM /Add-Driver).",
        run: system::inject_drivers,
    },
    Function {
        name: "MakeWindowsBootable",
        params: &[required("system", "path"), required("windows", "path")],
        returns: "",
        summary: "Create UEFI boot files for a Windows folder on the system partition (bcdboot) and allow test-signed drivers.",
        run: system::make_windows_bootable,
    },
    Function {
        name: "PartitionExists",
        params: &[required("partition", "descriptor")],
        returns: "boolean",
        summary: "Whether the descriptor matches a partition.",
        run: disk::partition_exists,
    },
    Function {
        name: "RemoveDirectory",
        params: &[required("folder", "path")],
        returns: "",
        summary: "Delete a folder and everything in it, if it exists.",
        run: files::remove_directory,
    },
    Function {
        name: "RemovePartition",
        params: &[required("partition", "descriptor")],
        returns: "",
        summary: "Remove a partition if it exists.",
        run: disk::remove_partition,
    },
    Function {
        name: "RemovePartitionSafe",
        params: &[required("partition", "descriptor")],
        returns: "",
        summary: "Remove a partition if it exists.",
        run: disk::remove_partition,
    },
    Function {
        name: "SetGptType",
        params: &[required("partition", "descriptor"), required("type", "string")],
        returns: "",
        summary: "Change the type of a partition to Esp, Basic, Reserved or Recovery.",
        run: disk::set_gpt_type,
    },
    Function {
        name: "SetPartitionLayout",
        params: &[required("disk", "integer"), required("layout", "string")],
        returns: "",
        summary: "Erase a disk and give it an empty GPT or MBR partition table.",
        run: disk::set_partition_layout,
    },
    Function {
        name: "SizeFromString",
        params: &[required("text", "string")],
        returns: "size",
        summary: "Turn text such as \"16GB\" into a size that can be compared.",
        run: disk::size_from_string,
    },
    Function {
        name: "Unmount",
        params: &[required("partition", "descriptor")],
        returns: "",
        summary: "Take a partition off its drive letter.",
        run: disk::unmount,
    },
    Function {
        name: "Unzip",
        params: &[required("source", "url or path"), required("destination", "path"), optional("folder", "string")],
        returns: "",
        summary: "Download and unpack a ZIP into destination\\folder (named after the ZIP by default). Skipped if already there.",
        run: files::unzip,
    },
    Function {
        name: "UnzipRoot",
        params: &[required("source", "url or path"), required("destination", "path"), optional("folder", "string")],
        returns: "",
        summary: "Like Unzip, but when everything in the ZIP is inside one top-level folder, unpack that folder's contents.",
        run: files::unzip_root,
    },
];

pub fn find(name: &str) -> Option<&'static Function> {
    FUNCTIONS.iter().find(|function| function.name == name)
}

/// Functions that change partitions or volumes, and so need a storage
/// backend that can modify disks.
pub const DISK_CHANGING: &[&str] = &[
    "AllocateSpace",
    "ApplyRpi3GptHack",
    "CreateGptPartition",
    "Format",
    "RemovePartition",
    "RemovePartitionSafe",
    "SetGptType",
    "SetPartitionLayout",
    "Unmount",
];

/// Functions that need administrator rights besides the disk-changing ones:
/// they run DISM, bcdedit or bcdboot, or may mount a partition.
pub const ELEVATED: &[&str] =
    &["ApplyWindowsImage", "BcdEdit", "BcdEditCreate", "GetPartitionRoot", "InjectDrivers", "MakeWindowsBootable"];

/// The function set, for the static checker.
pub struct Builtins;

impl Catalog for Builtins {
    fn arity(&self, name: &str) -> Option<Arity> {
        find(name).map(Function::arity)
    }
}

/// Connects the interpreter to the functions and their [`Context`].
pub struct Runner<'a> {
    pub ctx: &'a mut Context,
}

impl Host for Runner<'_> {
    fn has_function(&self, name: &str) -> bool {
        find(name).is_some()
    }

    fn call(&mut self, name: &str, args: Vec<Value>, _pos: Pos) -> Result<Value> {
        let function = find(name).ok_or_else(|| Error::msg(format!("'{name}' is not a known function")))?;
        let Arity { min, max } = function.arity();
        if args.len() < min || args.len() > max {
            return Err(Error::msg(format!("{} given {} argument(s); usage: {}", name, args.len(), function.signature())));
        }
        (function.run)(self.ctx, &Args { function, values: &args })
    }

    fn echo(&mut self, text: &str) {
        self.ctx.reporter.echo(text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique_and_sorted_for_listing() {
        let names: Vec<&str> = FUNCTIONS.iter().map(|f| f.name).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(names, sorted);
    }

    #[test]
    fn optional_parameters_come_last() {
        for function in FUNCTIONS {
            let first_optional = function.params.iter().position(|p| p.optional).unwrap_or(function.params.len());
            assert!(function.params[first_optional..].iter().all(|p| p.optional), "{}", function.name);
        }
    }

    #[test]
    fn signatures_read_naturally() {
        assert_eq!(find("GetDiskSize").unwrap().signature(), "GetDiskSize(disk: integer) -> size");
        assert_eq!(find("Unzip").unwrap().signature(), "Unzip(source: url or path, destination: path, [folder: string])");
        assert_eq!(find("CreateGptPartition").unwrap().arity(), Arity { min: 2, max: 4 });
        assert!(find("unzip").is_none(), "function names are case-sensitive");
    }
}
