# woa-deployer

A native tool that runs the deployment scripts of the
[WOA-Project Deployment-Feed](https://github.com/WOA-Project/Deployment-Feed):
the scripts that install Windows on ARM on the Lumia 950 / 950 XL and the
Raspberry Pi 3 / 4.

It comes as two programs of about 1 MB each, written in Rust directly on
Win32: `woa-deployer-gui.exe`, a window, and `woa-deployer.exe`, the same
thing for the command line. They need no .NET runtime and no bundled tools;
they use what ships with Windows (WinHTTP, `diskpart.exe`, `dism.exe`,
`bcdedit.exe`, `bcdboot.exe`).

![The window after a dry run of the Lumia 950 XL script](docs/window.png)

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
| Fetching a Windows image from Microsoft's servers (**Fetch image…** in the window, `image fetch`) | Works for Windows 10 22H2 ARM64: downloaded, assembled, and every file checked. The image has not been applied to a device |
| Installing the updates released since into a fetched image | Not implemented; the image is the build as first released |
| Taking the Windows image out of a ready-made disc image (`.iso`): one from Microsoft's server, one a browser downloaded, or one you have | Works: a real 7 GB disc image was downloaded from Microsoft's server and its image taken out. Downloading through a browser was tried with a stand-in for the browser, not with the real file hosts |
| The window | Works; tested by operating it, including a real deployment to a virtual disk and fetching a real image |
| The window restarting itself with administrator rights | Implemented; not covered by a test, because the Windows prompt cannot be answered by one |

`bcdboot` was left out of the virtual disk test on purpose: it was not
confirmed that it leaves the firmware boot entries of the machine it runs on
alone.

## The window

Start `woa-deployer-gui.exe`.

1. **Update device list** downloads the feed. Choose a device, or use
   **Open script…** for a script file of your own.
2. Fill in what the script asks for: the Windows image and which of the
   editions in it, the disk, sizes. If you have no image, **Fetch image…**
   gets one from Microsoft's servers (see below).
3. **Dry run** lists every step the script would take, against a copy of the
   disk's layout. It changes nothing and needs no administrator rights.
4. **Deploy** does it for real. Windows asks for administrator rights; the
   program then checks the script against the disk once more and asks you to
   confirm, naming the disk and what is on it.

The disk lists never offer the disk Windows runs from. They always offer two
made-up disks, a phone and a blank card, so that a script can be tried
without a device; those cannot be deployed to.

The list of editions is read from the image file itself, and says which
processor each is for. Choosing one that is not for ARM64 gets a note.

## Getting a Windows image

Microsoft never published Windows 10 for ARM64 as an image file. Its update
servers hand the build out in pieces, and the tool can fetch them and put
them together, the way [UUP dump](https://uupdump.net) does.

In the window, **Fetch image…** beside the box for the image lists the builds
of Windows for ARM64, newest first. Choose one, then a language, an edition
and the folder to keep images in, and press **Fetch**. The log and the
progress bar follow the download and then the making of the image, and when
it is done the image is filled in for the script.

![Choosing a build to fetch](docs/fetch.png)

While it runs, the button reads **Stop fetching**. Stopping loses nothing:
what was downloaded is kept, and fetching the same build again continues
from there. A build that was fetched before is used at once.

The same from the command line:

```
woa-deployer image builds "19045 arm64"
woa-deployer image choices 14a71780-0e53-4d34-a7a0-7a5b9eba8d63
woa-deployer image choices 14a71780-0e53-4d34-a7a0-7a5b9eba8d63 en-gb
woa-deployer image fetch 14a71780-0e53-4d34-a7a0-7a5b9eba8d63 --language en-gb --edition professional
```

The first three list what there is: builds, the languages of one, the
editions it has in a language. The last downloads about 3 GB from Microsoft,
checks every file against its checksum, and writes `install.wim` and
`winre.wim` into a folder under `%LOCALAPPDATA%\woa-deployer\Images`
(or `--to DIR`). It needs no administrator rights and no extra tools, and can
be stopped and started again.

Give that `install.wim` to a script as its image. When the image is applied,
`winre.wim` beside it is put in place as the recovery environment.

The image is the build as it was first released (for Windows 10 22H2, build
19041.1). Updates released since are not installed into it; Windows Update
does that once Windows is running. `image assemble <folder>` makes the image
from files that are already there, such as the `UUPs` folder of a UUP dump
download.

Which builds exist is asked of UUP dump's public service; the files come from
Microsoft. That service is run by volunteers, limits how often it may be
asked, and is not always there. So its answers are kept, in
`%LOCALAPPDATA%\woa-deployer\catalog.json`, for the window and the command
line alike:

- What a build is offered in (languages, editions) is asked once and known
  for a month.
- The list of builds is asked for again when it is a day old, or ten minutes
  old when you ask for it outright (**Search**, `image builds`).
- When the catalog cannot be reached or asks for patience, what it said
  before is used, however old, and the window and the command line say so.

What cannot be kept is the list of a build's download links, which stop
working within hours. A build that was never fetched therefore still needs
the catalog at the moment it is fetched; one that was fetched before does
not. When the window is told it asks too often and has nothing kept to fall
back on, it waits and asks again by itself; the command line reports it and
stops.

To ask a copy of UUP dump's software at another address instead, set
`WOA_DEPLOYER_CATALOG` to that address. The work is done by the `uup` library
in this repository, which has [its own README](uup/README.md).

### From a ready-made disc image

The other place to get an image from needs neither the catalog nor any
putting together: a disc image (`.iso`) of Windows holds a finished
`install.wim`, with the updates up to the day it was made. In the window for
fetching, **Get it from** switches to a list of such disc images for ARM64,
which is the page [massgrave.dev/windows_arm_links](https://massgrave.dev/windows_arm_links).
Choose a release and a language and press **Fetch**; the Windows image is
taken out of the disc image and filled in for the script, and which of its
editions to use is chosen there.

How the disc image itself is come by depends on where the list says it is:

- **On Microsoft's own server** (at the time of writing, Windows 11 Consumer
  25H2): it is downloaded as it is, and the download can be stopped and
  continued.
- **At buzzheavier.com or zerofs.link** (everything else, Windows 10
  included): these file hosts only give files to a browser. They check that
  there is a person at the other end, and this tool does not pretend to be
  one. So it opens the file's page in your browser and waits; download the
  file there, and it is taken from your Downloads folder (or the folder
  images are kept in) as soon as the browser has finished with it.

A disc image you have already can be used the same way: **Browse…** for the
image accepts an `.iso`.

Two things to know about files that do not come from Microsoft's server.
Nothing vouches for them: the list gives no checksums, so the tool cannot
tell whether a file is the one Microsoft made. It works out the file's
SHA-256 and shows it, for you to compare with the one Microsoft publishes.
And only those two file hosts are accepted; a link in the list to anywhere
else is left out. As with any copy of Windows, what such a disc image
installs needs a licence.

From the command line:

```
woa-deployer image isos
woa-deployer image iso "Windows 11 Consumer 25H2" --language English
woa-deployer image unpack D:\Downloads\some-windows.iso
```

The list is kept like the catalog's answers (asked for again when it is a
day old; a copy stands in when it cannot be read).
`WOA_DEPLOYER_ISO_LIST` names another address to read a list in the same
form from, and with `WOA_DEPLOYER_NO_BROWSER` set the window writes the
address of a page into its log instead of opening it.

## The command line

```
woa-deployer feed update                 Download the feed
woa-deployer feed list                   List its devices
woa-deployer check                       Check every script in the feed
woa-deployer disks                       List disks and partitions
woa-deployer images <file.wim>           List the images in a Windows image file
woa-deployer image ...                   Fetch a Windows image (see above)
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

`woa-deployer images` needs no administrator rights, unlike
`dism /Get-ImageInfo`.

Set the environment variable `WOA_DEPLOYER_TRACE` to see what is done to the
disk in detail, including the output of `diskpart`.

## Safety

Both programs go through the same code to check and run a script
(`src/session.rs`), so these hold for either.

- A dry run is the default. Running for real takes `--execute` and a typed
  confirmation, or the Deploy button and a dialog whose default is Cancel.
- Only the disk given for the script's `// Requires Disk` can be changed,
  whatever disk numbers the script passes to its functions.
- The disk that holds the running Windows is never changed.
- Before a real run starts, the script is rehearsed against a copy of the
  disk's layout, and the disk is read once more after the confirmation: if it
  is no longer the same disk with the same partitions, nothing is done.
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
- `ApplyWindowsImage` also puts a `winre.wim` found beside the image in place
  as the recovery environment, if the image has none of its own.
- `DisplayMarkdown` warns when the file is missing instead of stopping, and
  does not hold up the script: the window shows the document beside the
  deployment, as plain text.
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
  selected by name: `woa-deployer run "Raspberry Pi 4" ...`. The window lists
  them by name.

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
cargo test --workspace
```

Build with the MSVC toolchain: its linker embeds the manifest
(`woa-deployer-gui.manifest`) that gives the window the current look of
Windows controls and sharp text on high resolution displays.

The tests need neither administrator rights nor a network connection.
Disks, the network and the Windows tools are replaced by stand-ins.

The window has a test that operates it: it starts the program several times,
chooses from its lists, types, moves a slider, presses buttons and answers
its dialogs, then checks what the window shows and what ended up on disk. It
needs no administrator rights either; the one script it runs for real only
copies a file, and the catalog of Windows builds and the list of disc images
it asks are stand-ins on the same computer (`tests\catalog-server.ps1`) that
let nothing be downloaded. Where a browser would download a disc image, the
test puts a small one it has made into the folder, the way a browser does.
The program is given a profile folder of its own for the run, so the answers
it keeps there are the test's and not yours. Windows open and close on screen
while it runs.

```
cargo build
powershell -ExecutionPolicy Bypass -File tests\window.ps1
```

Add `-Online` to also download the published feed and dry-run one of its
scripts, and `-Shots <folder>` to save pictures of the window. To see the
layout at a display scale your machine does not have, set `WOA_DEPLOYER_DPI`
(144 is 150 %).

Two more options make a real image through the window, which takes some
minutes and about 14 GB of room:

- `-RealFiles <folder>` uses the files of Windows 10 22H2 (19045.7850,
  ARM64, English (United Kingdom), Pro) from a folder where they were
  downloaded before. It stops the work half way, closes the window half way,
  then lets it finish and gives the image to a dry run. Nothing is
  downloaded and the real catalog is not asked.
- `-RealImage` asks the real catalog and downloads the 3 GB as well, stopping
  half way once.

The real disk backend has its own test, which needs an elevated prompt:

```
cargo build
cargo test --no-run
powershell -ExecutionPolicy Bypass -File tests\real_disk.ps1
```

It creates an 8 GB virtual disk file, attaches it, and runs against it every
storage operation, one whole script through the command line, and the same
script through the window. It checks the result with the Windows storage
cmdlets, and detaches and deletes the file. It refuses any disk that is not
the virtual disk it just created.

| Module | Contents |
|---|---|
| `script` | Lexer, parser, static checker, interpreter, `// Requires` handling |
| `functions` | The functions scripts call, and the context they act through |
| `session` | Loading, checking, rehearsing and running one script: what both programs share |
| `storage` | Disk model, the simulated disks, the Win32 disk reader and (`storage::windows::modify`) writer |
| `net`, `archive`, `wim` | WinHTTP client, ZIP reader, reader for the image list of a `.wim` |
| `feed` | Feed manifest and download |
| `images` | Where fetched images and the catalog's answers are kept, and which catalog is asked |
| `isos`, `iso` | The list of ready-made disc images; downloading one, noticing that a browser has, and taking the Windows image out of it |
| `gui` | The window: `model` and `worker` are free of Win32 and unit-tested; `window`, `fetch` (choosing an image to fetch), `document` and `win32` are the Win32 side |
| `platform`, `cli` | Process runner, elevation check, command line |
| `uup` (its own crate, in `uup/`) | Fetching a build from Microsoft's servers and assembling an image |

## Acknowledgements

The scripts, the function set and their behaviour come from
[WOA Deployer](https://github.com/WOA-Project/WOA-Deployer) by José Manuel
Nieto, and from its successor [Deployer](https://github.com/SuperJMN/Deployer).
This is an independent implementation; it shares no code with either.

Fetching images follows [UUP dump](https://uupdump.net), whose service also
answers which builds exist; see [uup/README.md](uup/README.md). The list of
ready-made disc images is [massgrave.dev](https://massgrave.dev/windows_arm_links)'s.

Licensed under the MIT License; see `LICENSE`.
