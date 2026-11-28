//! Functions that drive the Windows deployment tools: bcdedit, bcdboot and DISM.

use std::path::Path;

use crate::error::{Error, Result};
use crate::functions::context::quote;
use crate::functions::{Args, Context, ProcessOutput, Tool};
use crate::script::value::Value;

pub(super) fn fail(_: &mut Context, args: &Args) -> Result<Value> {
    Err(Error::msg(format!("Script interrupted: {}", args.string(0)?)))
}

/// The last non-empty line of a tool's output, which is where these tools
/// put their error message.
fn last_line(output: &ProcessOutput) -> &str {
    output.output.lines().rev().map(str::trim).find(|line| !line.is_empty()).unwrap_or("no output")
}

fn bcdedit(ctx: &mut Context, store: &Path, command: &str) -> Result<ProcessOutput> {
    ctx.tool(Tool::BcdEdit, &format!("/STORE {} {command}", quote(store)), &mut |_| {})
}

pub(super) fn bcd_edit(ctx: &mut Context, args: &Args) -> Result<Value> {
    let store = ctx.path(&args.string(0)?)?;
    let output = bcdedit(ctx, &store, &args.string(1)?)?;
    // Scripts routinely issue commands that fail harmlessly, such as deleting
    // a value that is already gone, so a failure is shown but not fatal.
    if output.code != 0 {
        ctx.reporter.warn(&format!("bcdedit reported: {}", last_line(&output)));
    }
    Ok(Value::Unit)
}

pub(super) fn bcd_edit_create(ctx: &mut Context, args: &Args) -> Result<Value> {
    let store = ctx.path(&args.string(0)?)?;
    let (id, arguments) = (args.string(1)?, args.string(2)?);
    let listing = bcdedit(ctx, &store, &format!("/enum {{{id}}}"))?;
    // bcdedit prints the entry, braces and all, only when it exists.
    let exists = listing.output.contains('{') && listing.output.contains('}');
    if ctx.dry() {
        ctx.reporter
            .step(&format!("(only if that entry does not exist yet) bcdedit.exe /STORE {} /create {{{id}}} {arguments}", quote(&store)));
    } else if !exists {
        let output = bcdedit(ctx, &store, &format!("/create {{{id}}} {arguments}"))?;
        if output.code != 0 {
            ctx.reporter.warn(&format!("bcdedit reported: {}", last_line(&output)));
        }
    }
    Ok(Value::Unit)
}

pub(super) fn make_windows_bootable(ctx: &mut Context, args: &Args) -> Result<Value> {
    let (system, windows) = (ctx.path(&args.string(0)?)?, ctx.path(&args.string(1)?)?);
    // bcdboot wants the system volume as a bare drive, `S:`, not `S:\`.
    let system_volume = quote(&system).trim_end_matches('\\').to_string();
    let output = ctx.tool(Tool::BcdBoot, &format!("{} /f UEFI /s {system_volume} /l en-us", quote(&windows)), &mut |_| {})?;
    if output.code != 0 {
        return Err(Error::msg(format!("bcdboot failed with code {}: {}", output.code, last_line(&output))));
    }
    // The drivers these devices need are test-signed.
    let store = system.join("EFI").join("Microsoft").join("Boot").join("BCD");
    for setting in ["/set {default} testsigning on", "/set {default} nointegritychecks on"] {
        let output = bcdedit(ctx, &store, setting)?;
        if output.code != 0 {
            return Err(Error::msg(format!("bcdedit {setting} failed: {}", last_line(&output))));
        }
    }
    Ok(Value::Unit)
}

/// The fraction in a line of DISM progress output such as `[====   45.0%   ]`.
fn dism_progress(line: &str) -> Option<f64> {
    let percent = line.find('%')?;
    let start = line[..percent].rfind(|c: char| !(c.is_ascii_digit() || c == '.')).map_or(0, |at| at + 1);
    line[start..percent].parse::<f64>().ok().map(|value| (value / 100.0).clamp(0.0, 1.0))
}

pub(super) fn apply_windows_image(ctx: &mut Context, args: &Args) -> Result<Value> {
    let image = ctx.path(&args.string(0)?)?;
    let index = args.integer(1)?;
    let target = ctx.path(&args.string(2)?)?;
    if index < 1 {
        return Err(Error::msg(format!("image index {index} is not valid; the first image is 1")));
    }
    if !ctx.dry() && !image.is_file() {
        return Err(Error::msg(format!("image not found: {}", image.display())));
    }
    let arguments = format!("/Apply-Image /ImageFile:{} /Index:{index} /ApplyDir:{}", quote(&image), quote(&target));
    let (program, dry) = (Tool::Dism.path(), ctx.dry());
    ctx.reporter.step(&format!("dism.exe {arguments}"));
    if dry {
        add_recovery(ctx, &image, &target);
        return Ok(Value::Unit);
    }
    // Run through the shell directly, not `ctx.tool`, so progress can reach the reporter.
    let reporter = &mut ctx.reporter;
    let output = ctx.shell.run(&program, &arguments, &mut |line| {
        if let Some(fraction) = dism_progress(line) {
            reporter.progress(Some(fraction));
        }
    })?;
    ctx.reporter.progress(None);
    if output.code != 0 {
        return Err(Error::msg(format!("DISM could not apply the image (code {}): {}", output.code, last_line(&output))));
    }
    add_recovery(ctx, &image, &target);
    Ok(Value::Unit)
}

/// Where Windows keeps its recovery environment.
const RECOVERY: &str = r"Windows\System32\Recovery\Winre.wim";

/// An image from Microsoft's installation media has the recovery environment
/// inside. An image this tool made from a downloaded build does not: there
/// it is a file, `winre.wim`, beside the image. Put it where Windows looks
/// for it, unless the image brought its own.
///
/// Windows runs without it, so failing here is worth a warning and no more.
fn add_recovery(ctx: &mut Context, image: &Path, target: &Path) {
    let beside = image.with_file_name("winre.wim");
    let place = target.join(RECOVERY);
    if !beside.is_file() || beside == image {
        return;
    }
    if ctx.dry() {
        ctx.reporter.step(&format!("copy {} to {} unless the image has its own", beside.display(), place.display()));
        return;
    }
    if place.is_file() {
        return;
    }
    ctx.reporter.step(&format!("copy {} to {}", beside.display(), place.display()));
    let copied = place.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::copy(&beside, &place));
    if let Err(error) = copied {
        ctx.reporter.warn(&format!("the recovery environment could not be added: {error}"));
    }
}

pub(super) fn inject_drivers(ctx: &mut Context, args: &Args) -> Result<Value> {
    let (windows, drivers) = (ctx.path(&args.string(0)?)?, ctx.path(&args.string(1)?)?);
    let single_file = drivers.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("inf")) && (ctx.dry() || drivers.is_file());
    let recurse = if single_file { "" } else { " /Recurse" };
    let arguments = format!("/Add-Driver /Image:{} /Driver:{}{recurse}", quote(&windows), quote(&drivers));
    let output = ctx.tool(Tool::Dism, &arguments, &mut |_| {})?;
    if output.code != 0 {
        return Err(Error::msg(format!(
            "DISM could not add the drivers in {} (code {}): {}",
            drivers.display(),
            output.code,
            last_line(&output)
        )));
    }
    Ok(Value::Unit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::functions::context::testing::{Harness, harness};
    use crate::functions::{Mode, Runner};
    use crate::script::interp::Host;

    fn call(h: &mut Harness, name: &str, args: &[Value]) -> Result<Value> {
        Runner { ctx: &mut h.ctx }.call(name, args.to_vec(), Default::default())
    }

    fn s(text: &str) -> Value {
        Value::Str(text.into())
    }

    fn executing(replies: Vec<(&'static str, i32, &'static str)>) -> Harness {
        harness(Mode::Execute, Path::new(r"C:\Feed\Devices"), vec![], replies, vec![])
    }

    fn runs(h: &Harness) -> Vec<String> {
        h.lines().into_iter().filter(|line| line.starts_with("run: ")).collect()
    }

    const STORE: &str = r"E:\EFI\Microsoft\Boot\BCD";

    #[test]
    fn bcdedit_gets_the_command_verbatim() {
        let mut h = executing(vec![("/deletevalue", 1, "An error occurred.\r\nThe specified element could not be found.\r\n")]);
        call(&mut h, "BcdEdit", &[s(STORE), s(r#"/set {7619dcc9} description "Dummy, please ignore""#)]).unwrap();
        call(&mut h, "BcdEdit", &[s(STORE), s("/deletevalue {bootmgr} customactions")]).unwrap();
        assert_eq!(
            h.lines().iter().filter(|line| !line.starts_with("step: ")).collect::<Vec<_>>(),
            [
                r#"run: bcdedit.exe /STORE E:\EFI\Microsoft\Boot\BCD /set {7619dcc9} description "Dummy, please ignore""#,
                r"run: bcdedit.exe /STORE E:\EFI\Microsoft\Boot\BCD /deletevalue {bootmgr} customactions",
                "warn: bcdedit reported: The specified element could not be found.",
            ]
        );
    }

    #[test]
    fn entries_are_created_only_when_missing() {
        let mut fresh = executing(vec![("/enum", 1, "The specified entry type is invalid.")]);
        call(&mut fresh, "BcdEditCreate", &[s(STORE), s("7619dcca"), s(r#"/d "Windows 10" /application BOOTAPP"#)]).unwrap();
        assert_eq!(runs(&fresh).len(), 2);
        assert!(runs(&fresh)[1].ends_with(r#"/create {7619dcca} /d "Windows 10" /application BOOTAPP"#));

        let mut existing = executing(vec![("/enum", 0, "Windows Boot Application\r\nidentifier   {7619dcca}\r\n")]);
        call(&mut existing, "BcdEditCreate", &[s(STORE), s("7619dcca"), s("/d x")]).unwrap();
        assert_eq!(runs(&existing).len(), 1);
    }

    #[test]
    fn making_windows_bootable() {
        let mut h = executing(vec![]);
        call(&mut h, "MakeWindowsBootable", &[s("F:"), s(r"E:\Windows")]).unwrap();
        assert_eq!(
            runs(&h),
            [
                r"run: bcdboot.exe E:\Windows /f UEFI /s F: /l en-us",
                r"run: bcdedit.exe /STORE F:\EFI\Microsoft\Boot\BCD /set {default} testsigning on",
                r"run: bcdedit.exe /STORE F:\EFI\Microsoft\Boot\BCD /set {default} nointegritychecks on",
            ]
        );

        let mut failing = executing(vec![("/f UEFI", 15299, "Failure when attempting to copy boot files.")]);
        let err = call(&mut failing, "MakeWindowsBootable", &[s("F:"), s(r"E:\Windows")]).unwrap_err().to_string();
        assert!(err.contains("bcdboot failed with code 15299") && err.contains("copy boot files"), "{err}");
        assert_eq!(runs(&failing).len(), 1);
    }

    #[test]
    fn dism_command_lines() {
        let mut h = harness(Mode::DryRun, Path::new(r"C:\Feed\Devices"), vec![], vec![], vec![]);
        call(&mut h, "ApplyWindowsImage", &[s(r"D:\My Images\install.wim"), Value::Int(2), s("E:")]).unwrap();
        call(&mut h, "InjectDrivers", &[s("E:"), s(r"Packages\Drivers")]).unwrap();
        call(&mut h, "InjectDrivers", &[s("E:"), s(r"Packages\one\driver.inf")]).unwrap();
        assert_eq!(
            h.lines(),
            [
                r#"step: dism.exe /Apply-Image /ImageFile:"D:\My Images\install.wim" /Index:2 /ApplyDir:E:\"#,
                r"step: dism.exe /Add-Driver /Image:E:\ /Driver:C:\Feed\Devices\Packages\Drivers /Recurse",
                r"step: dism.exe /Add-Driver /Image:E:\ /Driver:C:\Feed\Devices\Packages\one\driver.inf",
            ]
        );
        assert!(call(&mut h, "ApplyWindowsImage", &[s("x.wim"), Value::Int(0), s("E:")]).is_err());
    }

    #[test]
    fn a_recovery_environment_beside_the_image_is_put_in_place() {
        let dir = std::env::temp_dir().join(format!("woa-deployer-recovery-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (images, target) = (dir.join("images"), dir.join("target"));
        std::fs::create_dir_all(&images).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        let image = images.join("install.wim");
        std::fs::write(&image, "an image").unwrap();
        let arguments = [s(&image.display().to_string()), Value::Int(1), s(&target.display().to_string())];
        let place = target.join(RECOVERY);

        // Nothing beside the image: nothing more is done.
        let mut h = executing(vec![]);
        call(&mut h, "ApplyWindowsImage", &arguments).unwrap();
        assert!(!place.exists());
        assert_eq!(h.lines().iter().filter(|line| line.starts_with("step: ")).count(), 1);

        std::fs::write(images.join("winre.wim"), "recovery").unwrap();
        let mut dry = harness(Mode::DryRun, &dir, vec![], vec![], vec![]);
        call(&mut dry, "ApplyWindowsImage", &arguments).unwrap();
        assert!(dry.lines()[1].starts_with("step: copy ") && dry.lines()[1].ends_with("unless the image has its own"), "{:?}", dry.lines());
        assert!(!place.exists(), "a dry run copies nothing");

        let mut h = executing(vec![]);
        call(&mut h, "ApplyWindowsImage", &arguments).unwrap();
        assert_eq!(std::fs::read_to_string(&place).unwrap(), "recovery");

        // An image that brought its own keeps it.
        std::fs::write(&place, "the image's own").unwrap();
        let mut h = executing(vec![]);
        call(&mut h, "ApplyWindowsImage", &arguments).unwrap();
        assert_eq!(std::fs::read_to_string(&place).unwrap(), "the image's own");
        assert_eq!(h.lines().iter().filter(|line| line.starts_with("step: ")).count(), 1);

        // When applying fails, nothing is added.
        std::fs::remove_file(&place).unwrap();
        let mut failing = executing(vec![("/Apply-Image", 5, "Error: 5\r\nAccess is denied.\r\n")]);
        assert!(call(&mut failing, "ApplyWindowsImage", &arguments).is_err());
        assert!(!place.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn dism_failures_stop_the_script() {
        let mut h = executing(vec![("/Add-Driver", 2, "Error: 2\r\n\r\nThe system cannot find the file specified.\r\n")]);
        let err = call(&mut h, "InjectDrivers", &[s("E:"), s(r"Packages\Drivers")]).unwrap_err().to_string();
        assert!(err.contains("code 2") && err.contains("cannot find the file"), "{err}");
        assert!(
            call(&mut h, "ApplyWindowsImage", &[s(r"Z:\absent.wim"), Value::Int(1), s("E:")])
                .unwrap_err()
                .to_string()
                .contains("image not found")
        );
    }

    #[test]
    fn progress_is_read_from_dism_output() {
        assert_eq!(dism_progress("[==========                 17.0%                          ]"), Some(0.17));
        assert_eq!(dism_progress("[==========================100.0%==========================]"), Some(1.0));
        assert_eq!(dism_progress("Applying image"), None);
        assert_eq!(dism_progress("100% sure"), Some(1.0));
    }

    #[test]
    fn fail_carries_the_reason() {
        let mut h = executing(vec![]);
        assert_eq!(call(&mut h, "Fail", &[s("not enough space")]).unwrap_err().to_string(), "Script interrupted: not enough space");
    }
}
