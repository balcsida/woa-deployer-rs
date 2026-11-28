# uup

A Rust library that fetches Windows images the way
[UUP dump](https://uupdump.net) does.

Microsoft does not publish every build of Windows as an image file; for
ARM64, Windows 10 never was. What its update servers hand out is the build in
pieces: one file that describes an edition, and dozens that hold the file
contents. This library gets the pieces and puts them together.

```rust
use std::path::Path;
use uup::assemble::{Compression, assemble};
use uup::{Catalog, Scope, Stop};

// `net` is your HTTP client, wrapped in the `uup::Transport` trait.
let builds = Catalog::new(&mut net).builds("19045 arm64")?;
let build = builds.iter().find(|build| build.is_complete()).expect("a build");

let files = Path::new(r"D:\Windows\files");
uup::fetch(&mut net, &build.id, "en-gb", "professional", Scope::Image, files, &mut |_| {})?;

let (work, image) = (Path::new(r"D:\Windows\references"), Path::new(r"D:\Windows\install.wim"));
let made = assemble(files, work, image, Compression::Lzx, &Stop::new(), &mut |_| {})?;
println!("{} and {}", made.image.display(), made.recovery.display());
```

## The three steps

| Step | Module | Needs |
|---|---|---|
| Ask which builds exist, in which languages and editions, and which files make one up | `catalog`, and `cache` to keep the answers | A `Transport` |
| Download the files from Microsoft's servers, checking each against its checksum | `download`, and `fetch` for both steps together | A `Transport` |
| Make an image file of them | `assemble` | Windows |

The first two steps are plain Rust and run anywhere. They reach the network
through the `Transport` trait, one function to implement, so the library uses
the HTTP client your program already has, with its proxy settings and
certificates. A transport that can also hand out further connections (a
second, optional function) gets several files downloaded at once.

The third uses two things that ship with Windows: `expand.exe` to unpack
packages, and the imaging library `wimgapi.dll`, the one DISM is built on, to
read the pieces and write the image. Nothing else has to be installed, and
no administrator rights are needed.

## What you get

`install.wim`, with the chosen edition as its one image, and `winre.wim`,
the recovery environment. An image from Microsoft's installation media has
the recovery environment inside; here it is a file beside the image, to be
copied to `Windows\System32\Recovery\Winre.wim` once the image has been
applied.

The image is the build **as it was first released**. For Windows 10 22H2
that is build 19041.1: the updates released since come as separate packages
(`Scope::ImageAndUpdates` downloads them), and this library does not install
them into the image yet. Windows Update does once Windows is running.

## Downloads that survive

Several gigabytes come over connections that break, from links that expire
within hours. So:

- A download can be stopped and started again. Files that are complete are
  recognised by their checksum; partial ones are continued where they stopped.
- Nothing gets its final name before its checksum (SHA-256, or SHA-1 where
  that is all the catalog has) has been confirmed.
- When the links expire, new ones are asked for and the download carries on.
- The catalog's answer is kept in the folder (`uup-set.json`), so starting
  again does not ask it a second time.

## Stopping

Fetching takes minutes at best, and whoever started it may think better of
it. A `Stop` is a request that can be made from another thread: give a copy
to the `Downloader` (and use `fetch_with`) and to `assemble`, call
`request()` on yours, and the work ends soon after with `Error::Stopped`.
Nothing is lost by it. A download keeps what has arrived; an image that is
half written is removed, and the packages unpacked for it are kept.

## The catalog

The answers about builds and files come from UUP dump's public interface at
`api.uupdump.net`, which asks Microsoft's update servers and publishes what
it learns. The files themselves come from Microsoft.

UUP dump is run by volunteers and limits how often it may be asked: a
handful of questions in a minute is already too many. It is also not always
there: while this was being written it answered nothing but "504 Gateway
Time-out" for some ten minutes. Two things in the library are for that.

`Cache` keeps the catalog's answers in a file and asks through it:

```rust
let mut kept = uup::Cache::open(Path::new(r"D:\Windows\catalog.json"));
let builds = kept.builds(&mut Catalog::new(&mut net), "19045 arm64", Duration::from_secs(600))?;
// builds.value, and builds.asked: when the catalog said so
```

What a build is offered in does not change, so languages and editions are
asked once and known for a month. The list of builds grows, so the caller
says how old an answer may be. When the catalog cannot be reached, or asks
for patience, the answer it gave before is returned whatever its age, with
the reason in `problem`; only a question that was never answered fails. An
answer the catalog now contradicts ("there is no such build") is dropped.
The list of a build's files is not kept here: its links stop working within
hours, and `fetch` keeps it beside the files for as long as it is of use.

`catalog::patiently` is for a program with someone waiting in front of it:
it wraps a question, and when the catalog says it is asked too often it
waits and asks again, a few times over a few minutes, telling the caller how
long each wait still is.

Anyone can run UUP dump's software themselves; `Catalog::at` takes another
address. A cache holds the answers of one catalog and starts afresh when it
is used with another.

What the catalog says is treated as coming from the network:

- a file is only downloaded from a host under `microsoft.com` or
  `windowsupdate.com`;
- its name must be a plain file name, so nothing can be written outside the
  download folder;
- its content must match the listed checksum.

## What has been tried

One build, end to end: Windows 10 22H2 for ARM64 (19045.7850), English (United
Kingdom), Pro. The image it made has the same number of folders and files and
the same total size as the one UUP dump's own converter made from the same
files, and every file in it matches its checksum.

Not tried or not done:

- **Applying the image to a device.**
- **Windows 11.** Its builds bring apps as separate packages and updates in
  another format; the base image should assemble the same way, but that has
  not been run.
- **Installing the updates** into the image.
- **Several editions in one image.**

## Why not everything Windows' library offers

Three findings from making this, noted in `src/assemble.rs`:

- The library opens the solid format of these files only when told to with
  an undocumented flag; DISM decides by the `.esd` file name.
- Written with LZX compression or with none, the image came out intact.
  Written with XPRESS compression, one file's data did not, so XPRESS is not
  offered.
- Taking a folder in as an image file needs administrator rights. The
  unpacked packages are therefore written by this library itself
  (`src/blobs.rs`): the format for a file that only offers contents by
  checksum is small.

## Testing

```
cargo test -p uup
```

needs no network: the tests bring their own, with connections that break,
servers that ignore requests to continue, damage in transit and links that
expire.

To assemble a real build, point the ignored test at a folder of its files
(the `UUPs` folder of a UUP dump download works) and at a folder to write to:

```
set UUP_TEST_SET=D:\UUPs
set UUP_TEST_OUT=D:\out
cargo test -p uup --release -- --ignored --nocapture
```

With `UUP_TEST_STOP=5` as well, the same test asks for the work to stop when
the image of Windows is 5 % written, and checks that it ends tidily.

## Acknowledgements

[UUP dump](https://uupdump.net) for the catalog, and for showing that this
can be done at all. Which file plays which part, and the order of the steps,
follow its converter (`uup-converter-wimlib` by abbodi1406), which was read
for what it does; no code was taken from it.

Licensed under the MIT License.
