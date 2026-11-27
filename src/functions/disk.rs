//! Functions that inspect and change disks and partitions.

use crate::error::{Error, Result};
use crate::functions::{Args, Context};
use crate::script::value::Value;
use crate::size::ByteSize;
use crate::storage::{Descriptor, Disk, FileSystem, GptType, Partition, PartitionStyle};

/// Parse a descriptor argument and look it up.
fn locate(ctx: &mut Context, args: &Args, index: usize) -> Result<(Descriptor, Disk, Option<Partition>)> {
    let text = args.string(index)?;
    let descriptor: Descriptor = text.parse()?;
    let disk = ctx.storage.disk(descriptor.disk)?;
    let partition = disk.find(&descriptor).cloned();
    Ok((descriptor, disk, partition))
}

fn describe(disk: u32, partition: &Partition) -> String {
    let name = if partition.name.is_empty() { String::new() } else { format!(" '{}'", partition.name) };
    format!("partition {}{name} of disk {disk}", partition.number)
}

fn missing(descriptor: &Descriptor) -> Error {
    Error::msg(format!("no partition matches {descriptor}"))
}

pub(super) fn partition_exists(ctx: &mut Context, args: &Args) -> Result<Value> {
    Ok(Value::Bool(locate(ctx, args, 0)?.2.is_some()))
}

pub(super) fn get_disk_size(ctx: &mut Context, args: &Args) -> Result<Value> {
    Ok(Value::Size(ctx.storage.disk(args.disk(0)?)?.available()))
}

pub(super) fn size_from_string(_: &mut Context, args: &Args) -> Result<Value> {
    args.string(0)?.parse().map(Value::Size)
}

/// Make sure the partition is mounted, and return its drive (`E:`).
fn ensure_mounted(ctx: &mut Context, disk: u32, partition: &Partition) -> Result<String> {
    if let Some(root) = partition.root() {
        return Ok(root);
    }
    ctx.writable_disk(disk)?;
    let letter = ctx.storage.assign_letter(disk, partition.number)?;
    ctx.reporter.step(&format!("mount {} on {letter}:", describe(disk, partition)));
    Ok(format!("{letter}:"))
}

pub(super) fn get_partition_root(ctx: &mut Context, args: &Args) -> Result<Value> {
    let (descriptor, disk, partition) = locate(ctx, args, 0)?;
    // The original returns an empty string here, which turns every path
    // built from it into a path on the current drive. Stop instead.
    let partition = partition.ok_or_else(|| missing(&descriptor))?;
    ensure_mounted(ctx, disk.number, &partition).map(Value::Str)
}

pub(super) fn create_gpt_partition(ctx: &mut Context, args: &Args) -> Result<Value> {
    let disk = args.disk(0)?;
    let ty = GptType::from_code(&args.string(1)?)?;
    let name = args.optional_string(2)?.unwrap_or_default();
    let size = match args.optional_string(3)?.as_deref().map(str::trim) {
        None | Some("" | "*") => None,
        Some(text) => Some(text.parse::<ByteSize>()?),
    };
    ctx.writable_disk(disk)?;
    let partition = ctx.storage.create_partition(disk, ty, &name, size)?;
    ctx.reporter.step(&format!(
        "create {} partition '{name}' on disk {disk}: partition {}, {}",
        ty.code(),
        partition.number,
        partition.size
    ));
    Ok(Value::Str(Descriptor::of(disk, &partition).to_string()))
}

pub(super) fn remove_partition(ctx: &mut Context, args: &Args) -> Result<Value> {
    let (_, disk, partition) = locate(ctx, args, 0)?;
    if let Some(partition) = partition {
        ctx.writable_disk(disk.number)?;
        ctx.storage.remove_partition(disk.number, partition.number)?;
        ctx.reporter.step(&format!("remove {} ({})", describe(disk.number, &partition), partition.size));
    }
    Ok(Value::Unit)
}

pub(super) fn set_gpt_type(ctx: &mut Context, args: &Args) -> Result<Value> {
    let (descriptor, disk, partition) = locate(ctx, args, 0)?;
    let ty = GptType::from_code(&args.string(1)?)?;
    let partition = partition.ok_or_else(|| missing(&descriptor))?;
    if partition.type_guid != Some(ty.guid()) {
        ctx.writable_disk(disk.number)?;
        ctx.storage.set_partition_type(disk.number, partition.number, ty)?;
        ctx.reporter.step(&format!("set the type of {} to {}", describe(disk.number, &partition), ty.code()));
    }
    Ok(Value::Unit)
}

pub(super) fn format(ctx: &mut Context, args: &Args) -> Result<Value> {
    let (descriptor, disk, partition) = locate(ctx, args, 0)?;
    let file_system = FileSystem::from_code(&args.string(1)?)?;
    let label = args.optional_string(2)?.unwrap_or_default();
    file_system.check_label(&label)?;
    let partition = partition.ok_or_else(|| missing(&descriptor))?;
    ctx.writable_disk(disk.number)?;
    ensure_mounted(ctx, disk.number, &partition)?;
    ctx.storage.format(disk.number, partition.number, file_system, &label)?;
    ctx.reporter.step(&format!("format {} as {} with label '{label}'", describe(disk.number, &partition), file_system.name()));
    Ok(Value::Unit)
}

pub(super) fn unmount(ctx: &mut Context, args: &Args) -> Result<Value> {
    let (_, disk, partition) = locate(ctx, args, 0)?;
    if let Some(partition) = partition.filter(|p| p.root().is_some()) {
        ctx.storage.remove_letter(disk.number, partition.number)?;
        ctx.reporter.step(&format!("unmount {}", describe(disk.number, &partition)));
    }
    Ok(Value::Unit)
}

pub(super) fn set_partition_layout(ctx: &mut Context, args: &Args) -> Result<Value> {
    let number = args.disk(0)?;
    let style = PartitionStyle::from_code(&args.string(1)?)?;
    if style == PartitionStyle::Raw {
        return Err(Error::msg("a disk can be given a GPT or MBR layout, not RAW"));
    }
    let disk = ctx.writable_disk(number)?;
    ctx.storage.clear(number, style)?;
    ctx.reporter.step(&format!(
        "erase disk {number} ({}, {}, {} partition(s)) and create an empty {} partition table",
        disk.friendly_name,
        disk.size,
        disk.partitions.len(),
        style.name()
    ));
    Ok(Value::Unit)
}

pub(super) fn allocate_space(ctx: &mut Context, args: &Args) -> Result<Value> {
    let (descriptor, disk, partition) = locate(ctx, args, 0)?;
    // A bare number is gigabytes, as in the first version of this function.
    let required = match args.value(1) {
        Some(Value::Int(_) | Value::Double(_)) => ByteSize((args.value(1).unwrap().to_f64()? * 1e9).round() as u64),
        _ => args.string(1)?.parse()?,
    };
    let partition = partition.ok_or_else(|| missing(&descriptor))?;
    if disk.has_enough_space(required) {
        return Ok(Value::Unit);
    }

    let shortfall = required.saturating_sub(disk.available());
    let current = partition.volume.as_ref().map_or(partition.size, |volume| volume.size);
    if shortfall >= current {
        return Err(Error::msg(format!(
            "cannot free {required} on disk {}: {} is only {current}",
            disk.number,
            describe(disk.number, &partition)
        )));
    }
    let new_size = current.saturating_sub(shortfall);
    ctx.writable_disk(disk.number)?;
    ctx.storage.resize_partition(disk.number, partition.number, new_size)?;
    ctx.reporter.step(&format!("shrink {} from {current} to {new_size}", describe(disk.number, &partition)));

    let after = ctx.storage.disk(disk.number)?;
    if !after.has_enough_space(required) {
        return Err(Error::msg(format!(
            "disk {} still has only {} free after shrinking; {required} is needed",
            disk.number,
            after.available()
        )));
    }
    Ok(Value::Unit)
}

pub(super) fn apply_rpi3_gpt_hack(ctx: &mut Context, args: &Args) -> Result<Value> {
    let disk = args.disk(0)?;
    ctx.writable_disk(disk)?;
    ctx.storage.apply_rpi3_gpt_hack(disk)?;
    ctx.reporter.step(&format!("adjust the partition table of disk {disk} so the Raspberry Pi 3 firmware can boot from it"));
    Ok(Value::Unit)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::functions::context::testing::{Harness, harness};
    use crate::functions::{Mode, Runner};
    use crate::script::interp::Host;
    use crate::storage::sim::SimStorage;

    fn phone() -> Harness {
        harness(Mode::DryRun, Path::new("."), vec![SimStorage::phone_disk(3)], vec![], vec![])
    }

    fn call(h: &mut Harness, name: &str, args: &[Value]) -> Result<Value> {
        Runner { ctx: &mut h.ctx }.call(name, args.to_vec(), Default::default())
    }

    fn s(text: &str) -> Value {
        Value::Str(text.into())
    }

    fn steps(h: &Harness) -> Vec<String> {
        h.lines().into_iter().filter_map(|line| line.strip_prefix("step: ").map(str::to_string)).collect()
    }

    #[test]
    fn queries() {
        let mut h = phone();
        assert_eq!(call(&mut h, "PartitionExists", &[s("Disk=3, Name='Data'")]).unwrap(), Value::Bool(true));
        assert_eq!(call(&mut h, "PartitionExists", &[s("Disk=3, Name='Windows'")]).unwrap(), Value::Bool(false));
        assert!(call(&mut h, "GetDiskSize", &[Value::Int(3)]).unwrap().to_size().unwrap() < ByteSize::from_mb(4));
        assert_eq!(call(&mut h, "SizeFromString", &[s("16GB")]).unwrap(), Value::Size(ByteSize::from_gb(16)));
        assert!(call(&mut h, "GetDiskSize", &[Value::Int(9)]).is_err());
        assert!(call(&mut h, "PartitionExists", &[s("EFIESP")]).unwrap_err().to_string().contains("not a partition descriptor"));
        assert_eq!(steps(&h), Vec::<String>::new(), "queries change nothing");
    }

    #[test]
    fn roots_are_mounted_on_demand() {
        let mut h = phone();
        let efi = s("Disk=3, Name='EFIESP'");
        assert_eq!(call(&mut h, "GetPartitionRoot", std::slice::from_ref(&efi)).unwrap(), s("D:"));
        assert_eq!(call(&mut h, "GetPartitionRoot", std::slice::from_ref(&efi)).unwrap(), s("D:"));
        assert_eq!(steps(&h), ["mount partition 2 'EFIESP' of disk 3 on D:"]);

        let err = call(&mut h, "GetPartitionRoot", &[s("Disk=3, Name='Windows'")]).unwrap_err().to_string();
        assert_eq!(err, "no partition matches Disk=3, Name='Windows'");

        call(&mut h, "Unmount", &[efi]).unwrap();
        assert_eq!(steps(&h).last().unwrap(), "unmount partition 2 'EFIESP' of disk 3");
    }

    /// The disk preparation of the Lumia scripts, step for step.
    #[test]
    fn preparing_a_phone() {
        let mut h = phone();
        for name in ["MSR", "Windows", "SYSTEM"] {
            call(&mut h, "RemovePartitionSafe", &[s(&format!("Disk=3, Name='{name}'"))]).unwrap();
        }
        call(&mut h, "AllocateSpace", &[s("Disk=3, Name='Data'"), s("16GB")]).unwrap();
        let system = call(&mut h, "CreateGptPartition", &[Value::Int(3), s("Esp"), s("SYSTEM"), s("100MB")]).unwrap();
        call(&mut h, "CreateGptPartition", &[Value::Int(3), s("Reserved"), s("MSR"), s("16MB")]).unwrap();
        let windows = call(&mut h, "CreateGptPartition", &[Value::Int(3), s("Basic"), s("Windows"), s("*")]).unwrap();
        assert_eq!(system, s("Disk=3, Name='SYSTEM', Label='', Number=5"));

        let system_root = call(&mut h, "GetPartitionRoot", std::slice::from_ref(&system)).unwrap();
        let windows_root = call(&mut h, "GetPartitionRoot", std::slice::from_ref(&windows)).unwrap();
        call(&mut h, "Format", &[system.clone(), s("Fat32"), s("SYSTEM")]).unwrap();
        call(&mut h, "Format", &[windows.clone(), s("Ntfs"), s("Windows")]).unwrap();
        call(&mut h, "SetGptType", &[system, s("Esp")]).unwrap();
        assert_eq!((system_root, windows_root), (s("D:"), s("E:")));

        let log = steps(&h);
        assert!(log[0].starts_with("shrink partition 4 'Data' of disk 3 from "), "{log:?}");
        assert_eq!(
            log[1..],
            [
                "create Esp partition 'SYSTEM' on disk 3: partition 5, 100 MB",
                "create Reserved partition 'MSR' on disk 3: partition 6, 16 MB",
                // Whatever is left of the 16 GB after the first two partitions and alignment.
                "create Basic partition 'Windows' on disk 3: partition 7, 15.88 GB",
                "mount partition 5 'SYSTEM' of disk 3 on D:",
                "mount partition 7 'Windows' of disk 3 on E:",
                "format partition 5 'SYSTEM' of disk 3 as FAT32 with label 'SYSTEM'",
                "format partition 7 'Windows' of disk 3 as NTFS with label 'Windows'",
            ]
        );

        // Running the preparation again finds the partitions and removes them first.
        call(&mut h, "RemovePartitionSafe", &[s("Disk=3, Name='Windows'")]).unwrap();
        assert!(steps(&h).last().unwrap().starts_with("remove partition 7 'Windows' of disk 3 (15.88 GB)"));
    }

    #[test]
    fn allocation_is_skipped_when_there_is_room_and_refused_when_impossible() {
        let mut h = phone();
        call(&mut h, "RemovePartition", &[s("Disk=3, Name='Data'")]).unwrap();
        call(&mut h, "AllocateSpace", &[s("Disk=3, Name='MainOS'"), Value::Int(16)]).unwrap();
        assert_eq!(steps(&h).len(), 1, "only the removal: {:?}", steps(&h));

        let mut full = phone();
        let err = call(&mut full, "AllocateSpace", &[s("Disk=3, Name='EFIESP'"), s("16GB")]).unwrap_err().to_string();
        assert!(err.contains("cannot free 16 GB"), "{err}");
        assert!(call(&mut full, "AllocateSpace", &[s("Disk=3, Name='Nope'"), s("16GB")]).is_err());
    }

    #[test]
    fn preparing_an_sd_card() {
        let mut h = harness(Mode::DryRun, Path::new("."), vec![SimStorage::profile("blank:32GB", 5).unwrap()], vec![], vec![]);
        call(&mut h, "SetPartitionLayout", &[Value::Int(5), s("GPT")]).unwrap();
        let system = call(&mut h, "CreateGptPartition", &[Value::Int(5), s("Basic"), s("SYSTEM"), s("100MB")]).unwrap();
        call(&mut h, "CreateGptPartition", &[Value::Int(5), s("Basic"), s("Windows")]).unwrap();
        // The firmware change copies from the FAT boot sector, so there has to be one first.
        let early = call(&mut h, "ApplyRpi3GptHack", &[Value::Int(5)]).unwrap_err().to_string();
        assert!(early.contains("no FAT partition"), "{early}");
        call(&mut h, "Format", &[system.clone(), s("Fat32"), s("SYSTEM")]).unwrap();
        call(&mut h, "ApplyRpi3GptHack", &[Value::Int(5)]).unwrap();
        call(&mut h, "SetGptType", &[system, s("Esp")]).unwrap();
        let log = steps(&h);
        assert_eq!(log[0], "erase disk 5 (Simulated blank disk, 32 GB, 0 partition(s)) and create an empty GPT partition table");
        assert_eq!(
            log[3..],
            [
                "mount partition 2 'SYSTEM' of disk 5 on D:",
                "format partition 2 'SYSTEM' of disk 5 as FAT32 with label 'SYSTEM'",
                "adjust the partition table of disk 5 so the Raspberry Pi 3 firmware can boot from it",
                "set the type of partition 2 'SYSTEM' of disk 5 to Esp",
            ]
        );
        assert!(call(&mut h, "Format", &[s("Disk=5, Name='SYSTEM'"), s("Fat32"), s("FAR TOO LONG A LABEL")]).is_err());
        assert!(call(&mut h, "SetPartitionLayout", &[Value::Int(5), s("RAW")]).is_err());
        assert!(call(&mut h, "CreateGptPartition", &[Value::Int(5), s("Swap")]).is_err());
    }

    #[test]
    fn nothing_touches_the_system_disk() {
        let mut system = SimStorage::phone_disk(0);
        system.is_system = true;
        let mut h = harness(Mode::DryRun, Path::new("."), vec![system], vec![], vec![]);
        let refused = |result: Result<Value>| result.unwrap_err().to_string().contains("refusing to modify disk 0");
        assert!(refused(call(&mut h, "SetPartitionLayout", &[Value::Int(0), s("GPT")])));
        assert!(refused(call(&mut h, "RemovePartition", &[s("Disk=0, Name='Data'")])));
        assert!(refused(call(&mut h, "CreateGptPartition", &[Value::Int(0), s("Basic")])));
        assert!(refused(call(&mut h, "Format", &[s("Disk=0, Name='Data'"), s("Ntfs")])));
        assert!(refused(call(&mut h, "AllocateSpace", &[s("Disk=0, Name='Data'"), s("16GB")])));
        assert!(refused(call(&mut h, "GetPartitionRoot", &[s("Disk=0, Name='Data'")])));
        assert!(refused(call(&mut h, "ApplyRpi3GptHack", &[Value::Int(0)])));
        // Reading is fine.
        assert_eq!(call(&mut h, "PartitionExists", &[s("Disk=0, Name='Data'")]).unwrap(), Value::Bool(true));
        assert_eq!(steps(&h), Vec::<String>::new());
    }
}
