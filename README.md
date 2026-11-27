# woa-deployer

A native command-line tool that runs the deployment scripts of the
[WOA-Project Deployment-Feed](https://github.com/WOA-Project/Deployment-Feed):
the scripts that install Windows on ARM on the Lumia 950 / 950 XL and the
Raspberry Pi 3 / 4.

It is a single executable of under 1 MB, written in Rust directly on Win32.
It needs no .NET runtime and no bundled tools; it uses what ships with
Windows (WinHTTP, `diskpart.exe`, `dism.exe`, `bcdedit.exe`, `bcdboot.exe`).

## Status

**Early. Every step has been run on a virtual disk; none has been run on a
phone or a Raspberry Pi.**

| Area | State |
|---|---|
| Script language: parsing, static checks, interpreter | Works |
| All 24 functions the published feed calls, in dry runs | Works |
| Downloads: GitHub releases, Azure DevOps artifacts, ZIP unpacking | Works for real |
| Reading disks and partitions | Works, without administrator rights |
| Changing disks: wiping, creating, removing, shrinking, formatting, mounting, retyping | Works on a virtual disk |
| `ApplyRpi3GptHack` | Works on a virtual disk; checked at the level of the sector it writes |
| Applying an image and editing a boot store (`dism`, `bcdedit`) | Works on a virtual disk, with a tiny test image |
| `MakeWindowsBootable` (`bcdboot`) and `InjectDrivers` | Implemented; never run |
| Growing a partition | Not implemented |
| Graphical interface | Not started |

`bcdboot` was left out of the virtual disk test on purpose: it was not
confirmed that it leaves the firmware boot entries of the machine it runs on
alone.

## Usage

```
woa-deployer feed update                 Download the feed
woa-deployer feed list                   List its devices
woa-deployer check                       Check every script in the feed
woa-deployer disks                       List disks and partitions
woa-deployer functions                   List the functions scripts can call
woa-deployer run <script | device> ...   Run a script (a dry run by default)
```

A dry run of the Lumia 950 XL script against a made-up phone:

```
woa-deployer run Cityman --simulate phone --set Disk=3 --set WimFile=D:\install.wim
```

It prints every step the script would take: the partitions it would remove,
shrink and create, the files it would download, and the exact `bcdedit` and
DISM command lines.

Without `--simulate`, a dry run works on a copy of the layout of the real disk
you name with `--set Disk=N`. It reads that disk and never writes to it.
`--offline` skips the lookups of the latest releases.

Values a script declares with `// Requires` are given with `--set NAME=VALUE`;
run a script without them to see what it needs. Other names given with `--set`
become variables of the script.

`--execute` runs the script for real, from an elevated prompt. Before it
starts, the script is rehearsed against a copy of the current disk layout, so
one that is bound to fail (no such partition, not enough space) stops before
anything has been changed.

Set the environment variable `WOA_DEPLOYER_TRACE` to see what is done to the
disk in detail, including the output of `diskpart`.

## Safety

- A dry run is the default. Executing needs `--execute` and a typed confirmation.
- Only the disk given for the script's `// Requires Disk` can be changed,
  whatever disk numbers the script passes to its functions.
- The disk that holds the running Windows is never changed.
- A path that names no drive (what `"{root}\EFI"` becomes when a partition was
  not found) is refused, where the original would write to the current drive.
- A volume label the file system cannot hold is refused before formatting.
  Windows would format first and fail on the label afterwards.
- Archives are unpacked to a temporary folder and renamed, and entries that
  would escape the target folder are rejected.
- `feed update` only replaces a folder that already holds a feed.

## The script language

```
// Requires Disk "Disk" As "Select the disk of your phone"

Main
{
	packages = "Packages";
	root = GetPartitionRoot("Disk={Disk}, Name='EFIESP'");
	if (GetDiskSize(Disk) < SizeFromString("16GB"))
	{
		Fail("Not enough free space");
	}
	'Copying files'
	Copy("{packages}\UEFI.elf", "{root}\");
}
```

A script is a list of procedures; `Main` runs first. Statements are procedure
or function calls, assignments, `'messages'` and `if`/`else`. Variables are
global. In strings, `{name}` inserts a variable, `{{` and `}}` are literal
braces and `""` is a literal quote. `examples/scripts` has two complete,
commented scripts.

### Differences from the original tool

The aim is to run the published scripts unchanged. Where the original's
behaviour is unsafe or looks like a mistake, this tool differs:

- `GetPartitionRoot`, `Format` and `SetGptType` fail when the partition does not
  exist. The original returns an empty path or silently does nothing.
- A partition descriptor with an empty label or name matches nothing, instead
  of the first unlabelled volume.
- `DisplayMarkdown` warns when the file is missing instead of stopping.
- `<=` and `>=` mean what they say; in the original they are swapped.
- A `//` comment may follow code on a line.
- `UnzipRoot` only drops a top-level folder that contains every file.
- `AzureDevOpsArtifact` uses the newest build that succeeded, not the newest build.
- The release list of a repository is fetched once per run, not once per asset.
- `ApplyRpi3GptHack` finds the FAT partition wherever it starts. The original
  assumes it starts 1 MiB into the disk; after `diskpart` has converted a disk
  to GPT and added its reserved partition, it starts at 16 MiB.
- Sizes follow the same library as the original: `MB` and `GB` are decimal,
  `MiB` and `GiB` binary.

### Two problems in the published feed

- The Lumia scripts show `Packages\Changelog\changelog.md`, but the archive
  unpacks to `Packages\Changelog\Changelog\changelog.md`. Here that is a warning.
- Raspberry Pi 3 and 4 share the device code `RPi3`, so they have to be
  selected by name: `woa-deployer run "Raspberry Pi 4" ...`.

## How disks are changed

New partitions are written with the disk layout I/O controls
(`IOCTL_DISK_SET_DRIVE_LAYOUT_EX`), which let the kernel maintain both copies
of the partition table and allow a partition to be named. Drive letters are
set with the mount point API, or by `diskpart` for a volume that API cannot
reach, such as a new EFI system partition. Wiping, formatting, shrinking,
retyping and removing are left to `diskpart`, driven by a script; it is judged
by its exit code and by reading the disk back, because its output is localised.

Dry runs place partitions with the same code as real runs, on a model of the
disk, so the layout a dry run prints is the layout a real run produces.

## Building and testing

```
cargo build --release
cargo test
```

`cargo test` needs neither administrator rights nor a network connection.
Disks, the network and the Windows tools are replaced by stand-ins.

The real disk backend has its own test, which needs an elevated prompt:

```
cargo build
cargo test --no-run
powershell -ExecutionPolicy Bypass -File tests\real_disk.ps1
```

It creates an 8 GB virtual disk file, attaches it, runs every storage
operation and one whole script against it, checks the result with the Windows
storage cmdlets, and detaches and deletes the file. It refuses any disk that
is not the virtual disk it just created.

| Module | Contents |
|---|---|
| `script` | Lexer, parser, static checker, interpreter, `// Requires` handling |
| `functions` | The functions scripts call, and the context they act through |
| `storage` | Disk model, the simulated disks, the Win32 disk reader and (`storage::windows::modify`) writer |
| `net`, `archive` | WinHTTP client and ZIP reader |
| `feed` | Feed manifest and download |
| `platform`, `cli` | Process runner, elevation check, command line |

## Acknowledgements

The scripts, the function set and their behaviour come from
[WOA Deployer](https://github.com/WOA-Project/WOA-Deployer) by José Manuel
Nieto, and from its successor [Deployer](https://github.com/SuperJMN/Deployer).
This is an independent implementation; it shares no code with either.

Licensed under the MIT License; see `LICENSE`.
