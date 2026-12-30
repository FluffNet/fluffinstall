//! Performs the installation and reports each visible stage to the interface.

mod busy;
mod storage;
use storage::Layer;
pub mod encryption;

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread;
use std::time::Duration;

// Some firmware hides the EFI directory if the FAT label is also EFI.
const BOOT_LABEL: &str = "FL-BOOT";
const MIN_STORAGE_GIB: u64 = 20;
const PACKAGE_LIST: &str = include_str!("../packages.txt");
const FLUFFSETUP_SUDOERS_PATH: &str = "/etc/sudoers.d/90-fluffsetup-temporary";
const FLUFFSETUP_DESKTOP_SOURCE: &str = "/usr/lib/fluffinstall/fluffsetup/fluffsetup.desktop";
const FLUFFSETUP_SESSION_SOURCE: &str = "/usr/lib/fluffinstall/fluffsetup/fluffsetup-session";
const FLUFFSETUP_BINARY_SOURCE: &str = "/usr/lib/fluffinstall/fluffsetup/fluffsetup";
const GRUB_CONFIG_SOURCE: &str = "/etc/default/grub";
const GRUB_LINUX_SOURCE: &str = "/etc/grub.d/10_linux";
const FLU_WORKER_PATH: &str = "/usr/lib/flufflinux-update/flufflinux-update-worker";

#[derive(Clone, Debug)]
pub struct Progress {
    pub overall: i32,
    pub completed: i32,
    pub total: i32,
    pub status: String,
    pub detail: String,
    pub cancellation_allowed: bool,
    pub update_failed: bool,
}

fn report(
    callback: &mut impl FnMut(Progress),
    overall: i32,
    completed: i32,
    total: i32,
    status: &str,
) {
    callback(Progress {
        overall,
        completed,
        total,
        status: status.to_string(),
        detail: String::new(),
        cancellation_allowed: true,
        update_failed: false,
    });
}

fn report_with_detail(
    callback: &mut impl FnMut(Progress),
    overall: i32,
    completed: i32,
    total: i32,
    status: &str,
    detail: &str,
) {
    callback(Progress {
        overall,
        completed,
        total,
        status: status.to_string(),
        detail: detail.to_string(),
        cancellation_allowed: true,
        update_failed: false,
    });
}

fn report_update(
    callback: &mut impl FnMut(Progress),
    progress: i32,
    phase: &str,
    status: &str,
    detail: &str,
) {
    let overall = match phase {
        "downloading" => 95 + progress.clamp(0, 100) / 100,
        "installing" => 96 + progress.clamp(0, 100) * 2 / 100,
        "complete" => 98,
        _ => 95,
    };
    callback(Progress {
        overall,
        completed: progress.clamp(0, 100),
        total: 100,
        status: status.to_string(),
        detail: detail.to_string(),
        cancellation_allowed: false,
        update_failed: false,
    });
}

fn report_skipped_update(callback: &mut impl FnMut(Progress), reason: &str) {
    callback(Progress {
        overall: 98,
        completed: 0,
        total: 0,
        status: "System update skipped".to_string(),
        detail: reason.to_string(),
        cancellation_allowed: false,
        update_failed: true,
    });
}

const CANCELLED_MESSAGE: &str = "Installation cancelled.";
// Only one installation can run at a time. These values let the interface
// stop the complete privileged process group instead of only its first child.
static INSTALLATION_CANCELLABLE: AtomicBool = AtomicBool::new(false);
static INSTALLATION_CANCEL_REQUESTED: AtomicBool = AtomicBool::new(false);
static ACTIVE_INSTALLATION_PROCESS_GROUP: AtomicU32 = AtomicU32::new(0);

fn check_cancelled(cancel_requested: &AtomicBool) -> Result<(), String> {
    if cancel_requested.load(Ordering::Relaxed) {
        Err(CANCELLED_MESSAGE.to_string())
    } else {
        Ok(())
    }
}

fn validate_fluffsetup_session_files() -> Result<(), String> {
    let missing_files = [
        FLUFFSETUP_DESKTOP_SOURCE,
        FLUFFSETUP_SESSION_SOURCE,
        FLUFFSETUP_BINARY_SOURCE,
        GRUB_CONFIG_SOURCE,
        GRUB_LINUX_SOURCE,
    ]
    .into_iter()
    .filter(|path| !fs::metadata(path).is_ok_and(|metadata| metadata.is_file()))
    .collect::<Vec<_>>();

    if missing_files.is_empty() {
        Ok(())
    } else {
        eprintln!(
            "Missing pre-installation files: {}",
            missing_files.join(", ")
        );
        Err("Installation files are missing, the drive was not formatted.".to_string())
    }
}

fn configuration_assignment_contains(contents: &str, key: &str, expected: &str) -> bool {
    contents.lines().map(str::trim).any(|line| {
        if line.starts_with('#') {
            return false;
        }
        let Some(value) = line
            .strip_prefix(key)
            .and_then(|remainder| remainder.strip_prefix('='))
        else {
            return false;
        };
        value
            .trim()
            .trim_matches(|character| matches!(character, '"' | '\'' | '(' | ')'))
            .split_whitespace()
            .any(|word| word == expected)
    })
}

fn ensure_mkinitcpio_plymouth(contents: &str) -> Result<String, String> {
    let mut found_hooks = false;
    let mut updated = String::with_capacity(contents.len() + 10);

    for segment in contents.split_inclusive('\n') {
        let (line, newline) = segment
            .strip_suffix('\n')
            .map_or((segment, ""), |line| (line, "\n"));
        let trimmed = line.trim_start();

        if trimmed.starts_with('#') || !trimmed.starts_with("HOOKS=") {
            updated.push_str(line);
            updated.push_str(newline);
            continue;
        }

        found_hooks = true;
        if configuration_assignment_contains(line, "HOOKS", "plymouth") {
            updated.push_str(line);
            updated.push_str(newline);
            continue;
        }

        let opening = line
            .find('(')
            .ok_or_else(|| "The target mkinitcpio HOOKS assignment is malformed.".to_string())?;
        let closing = line
            .rfind(')')
            .filter(|closing| *closing > opening)
            .ok_or_else(|| "The target mkinitcpio HOOKS assignment is malformed.".to_string())?;
        let mut hooks = line[opening + 1..closing]
            .split_whitespace()
            .collect::<Vec<_>>();
        let device_manager = hooks
            .iter()
            .position(|hook| matches!(*hook, "systemd" | "udev"))
            .ok_or_else(|| {
                "The target mkinitcpio configuration has no systemd or udev hook.".to_string()
            })?;
        hooks.insert(device_manager + 1, "plymouth");

        updated.push_str(&line[..=opening]);
        updated.push_str(&hooks.join(" "));
        updated.push_str(&line[closing..]);
        updated.push_str(newline);
    }

    if found_hooks {
        Ok(updated)
    } else {
        Err("The target mkinitcpio configuration has no HOOKS assignment.".to_string())
    }
}

fn ensure_grub_splash(contents: &str) -> Result<String, String> {
    let mut found_command_line = false;
    let mut updated = String::with_capacity(contents.len() + 7);

    for segment in contents.split_inclusive('\n') {
        let (line, newline) = segment
            .strip_suffix('\n')
            .map_or((segment, ""), |line| (line, "\n"));
        let trimmed = line.trim_start();

        if trimmed.starts_with('#') || !trimmed.starts_with("GRUB_CMDLINE_LINUX_DEFAULT=") {
            updated.push_str(line);
            updated.push_str(newline);
            continue;
        }

        found_command_line = true;
        if configuration_assignment_contains(line, "GRUB_CMDLINE_LINUX_DEFAULT", "splash") {
            updated.push_str(line);
            updated.push_str(newline);
            continue;
        }

        let opening = line
            .find('"')
            .ok_or_else(|| "The target GRUB command line is malformed.".to_string())?;
        let closing = line
            .rfind('"')
            .filter(|closing| *closing > opening)
            .ok_or_else(|| "The target GRUB command line is malformed.".to_string())?;
        let value = &line[opening + 1..closing];

        updated.push_str(&line[..=opening]);
        updated.push_str(value);
        if !value.is_empty() {
            updated.push(' ');
        }
        updated.push_str("splash");
        updated.push_str(&line[closing..]);
        updated.push_str(newline);
    }

    if found_command_line {
        Ok(updated)
    } else {
        Err("The target GRUB configuration has no default kernel command line.".to_string())
    }
}

fn ensure_target_plymouth_configuration() -> Result<(), String> {
    let mkinitcpio_path = "/mnt/etc/mkinitcpio.conf";
    let mkinitcpio = fs::read_to_string(mkinitcpio_path)
        .map_err(|error| format!("Failed to read the target mkinitcpio configuration: {error}"))?;
    let updated_mkinitcpio = ensure_mkinitcpio_plymouth(&mkinitcpio)?;
    if updated_mkinitcpio != mkinitcpio {
        fs::write(mkinitcpio_path, updated_mkinitcpio).map_err(|error| {
            format!("Failed to update the target mkinitcpio configuration: {error}")
        })?;
    }

    let grub_path = "/mnt/etc/default/grub";
    let grub = fs::read_to_string(grub_path)
        .map_err(|error| format!("Failed to read the target GRUB configuration: {error}"))?;
    let updated_grub = ensure_grub_splash(&grub)?;
    if updated_grub != grub {
        fs::write(grub_path, updated_grub)
            .map_err(|error| format!("Failed to update the target GRUB configuration: {error}"))?;
    }

    Ok(())
}

fn verify_plymouth_configuration() -> Result<(), String> {
    let theme_path = "/mnt/usr/share/plymouth/themes/FluffLinux/FluffLinux.plymouth";
    if !fs::metadata(theme_path).is_ok_and(|metadata| metadata.is_file()) {
        return Err(
            "Failed to configure system splash: the FluffLinux Plymouth theme is missing."
                .to_string(),
        );
    }

    let plymouth = fs::read_to_string("/mnt/etc/plymouth/plymouthd.conf")
        .map_err(|error| format!("Failed to verify the Plymouth theme: {error}"))?;
    if !configuration_assignment_contains(&plymouth, "Theme", "FluffLinux") {
        return Err(
            "Failed to configure system splash: the FluffLinux Plymouth theme was not selected."
                .to_string(),
        );
    }

    let mkinitcpio = fs::read_to_string("/mnt/etc/mkinitcpio.conf")
        .map_err(|error| format!("Failed to verify the mkinitcpio configuration: {error}"))?;
    if !configuration_assignment_contains(&mkinitcpio, "HOOKS", "plymouth") {
        return Err(
            "Failed to configure system splash: the mkinitcpio Plymouth hook is missing."
                .to_string(),
        );
    }

    let grub = fs::read_to_string("/mnt/etc/default/grub")
        .map_err(|error| format!("Failed to verify the GRUB configuration: {error}"))?;
    if !configuration_assignment_contains(&grub, "GRUB_CMDLINE_LINUX_DEFAULT", "splash") {
        return Err(
            "Failed to configure system splash: the GRUB splash parameter is missing.".to_string(),
        );
    }

    Ok(())
}

fn validate_system_update_files() -> Result<(), String> {
    let missing_files = [FLU_WORKER_PATH]
        .into_iter()
        .filter(|path| !fs::metadata(path).is_ok_and(|metadata| metadata.is_file()))
        .collect::<Vec<_>>();

    if missing_files.is_empty() {
        Ok(())
    } else {
        eprintln!(
            "Missing system update integration files: {}",
            missing_files.join(", ")
        );
        Err("System update files are missing, the drive was not formatted.".to_string())
    }
}

fn privileged_program(command: &str) -> String {
    format!("/usr/bin/{command}")
}

fn track_privileged_child(child: &Child) {
    let process_group_id = child.id();
    if INSTALLATION_CANCELLABLE.load(Ordering::Acquire) {
        ACTIVE_INSTALLATION_PROCESS_GROUP.store(process_group_id, Ordering::Release);
        if INSTALLATION_CANCEL_REQUESTED.load(Ordering::Acquire) {
            force_kill_process_group(process_group_id);
        }
    }
}

fn clear_tracked_child(process_group_id: u32) {
    let _ = ACTIVE_INSTALLATION_PROCESS_GROUP.compare_exchange(
        process_group_id,
        0,
        Ordering::AcqRel,
        Ordering::Acquire,
    );
}

fn wait_for_privileged_child(child: &mut Child) -> std::io::Result<ExitStatus> {
    let process_group_id = child.id();
    track_privileged_child(child);
    let result = child.wait();
    clear_tracked_child(process_group_id);
    result
}

pub(crate) fn request_installation_cancellation() {
    INSTALLATION_CANCEL_REQUESTED.store(true, Ordering::Release);
}

pub(crate) fn cancel_active_installation_process() {
    request_installation_cancellation();
    let process_group_id = ACTIVE_INSTALLATION_PROCESS_GROUP.load(Ordering::Acquire);
    if process_group_id != 0 {
        force_kill_process_group(process_group_id);
    }
}

fn begin_cancellable_installation(cancel_already_requested: bool) {
    ACTIVE_INSTALLATION_PROCESS_GROUP.store(0, Ordering::Release);
    INSTALLATION_CANCEL_REQUESTED.store(cancel_already_requested, Ordering::Release);
    INSTALLATION_CANCELLABLE.store(true, Ordering::Release);
}

fn stop_tracking_for_cleanup() {
    INSTALLATION_CANCELLABLE.store(false, Ordering::Release);
    ACTIVE_INSTALLATION_PROCESS_GROUP.store(0, Ordering::Release);
}

fn finish_cancellable_installation() {
    stop_tracking_for_cleanup();
    INSTALLATION_CANCEL_REQUESTED.store(false, Ordering::Release);
}

fn run(command: &str, args: &[&str]) -> Result<(), String> {
    let mut child = Command::new("pkexec")
        .process_group(0)
        .arg(privileged_program(command))
        .args(args)
        .spawn()
        .map_err(|_| generic_command_error(command))?;
    let status =
        wait_for_privileged_child(&mut child).map_err(|_| generic_command_error(command))?;
    if INSTALLATION_CANCEL_REQUESTED.load(Ordering::Acquire) {
        Err(CANCELLED_MESSAGE.to_string())
    } else if status.success() {
        Ok(())
    } else {
        Err(generic_command_error(command))
    }
}

fn run_cleanup(command: &str, args: &[&str]) -> Result<(), String> {
    let status = Command::new("pkexec")
        .arg(privileged_program(command))
        .args(args)
        .status()
        .map_err(|_| generic_command_error(command))?;
    if status.success() {
        Ok(())
    } else {
        Err(generic_command_error(command))
    }
}

fn command_output(command: &str, args: &[&str]) -> std::io::Result<std::process::Output> {
    // Read only helper commands still get their own process group so they can
    // be stopped immediately during cancellation.
    let child = Command::new(command)
        .process_group(0)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let process_group_id = child.id();
    track_privileged_child(&child);
    let result = child.wait_with_output();
    clear_tracked_child(process_group_id);
    result
}

fn generic_command_error(command: &str) -> String {
    if matches!(
        command,
        "wipefs" | "parted" | "mkfs.fat" | "mkfs.btrfs" | "btrfs" | "mount" | "swapon"
    ) {
        format!("Failed to format drive - {command} failed.")
    } else {
        format!("Failed to configure system - {command} failed.")
    }
}

fn target_fstab(generated: &str) -> Result<String, String> {
    // genfstab includes active swap from the entire live session, even outside /mnt.
    let mut result = String::new();
    let mut has_root = false;
    for line in generated.lines() {
        let mut fields = line.split_ascii_whitespace();
        let Some(source) = fields.next() else {
            continue;
        };
        if source.starts_with('#') {
            continue;
        }
        let mount = fields.next();
        match fields.next() {
            Some("swap") => continue,
            None => return Err("Invalid filesystem entry from genfstab.".into()),
            _ => {}
        }
        has_root |= mount == Some("/");
        result.push_str(line);
        result.push('\n');
    }
    if !has_root {
        return Err("Missing root filesystem in generated fstab.".into());
    }
    result.push_str("/swap/swapfile none swap defaults 0 0\n");
    Ok(result)
}

fn write_target_fstab() -> Result<(), String> {
    let output = command_output("pkexec", &["/usr/bin/genfstab", "-U", "/mnt"])
        .map_err(|_| generic_command_error("genfstab"))?;
    if !output.status.success() {
        return Err(generic_command_error("genfstab"));
    }
    let generated =
        std::str::from_utf8(&output.stdout).map_err(|_| generic_command_error("genfstab"))?;
    let contents = target_fstab(generated)?;
    run(
        "sh",
        &[
            "-c",
            r#"printf '%s' "$1" > /mnt/etc/fstab"#,
            "sh",
            &contents,
        ],
    )
}

fn run_bootloader(command: &str, args: &[&str]) -> Result<(), String> {
    let mut child = Command::new("pkexec")
        .process_group(0)
        .arg(privileged_program(command))
        .args(args)
        .spawn()
        .map_err(|_| "Failed to configure bootloader.".to_string())?;
    let status = wait_for_privileged_child(&mut child)
        .map_err(|_| "Failed to configure bootloader.".to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err("Failed to configure bootloader.".to_string())
    }
}

fn format_drive(command: &str, args: &[&str]) -> Result<(), String> {
    run(command, args).map_err(|error| {
        if error == CANCELLED_MESSAGE {
            error
        } else {
            format!("Failed to format drive - {command} failed.")
        }
    })
}

fn field(line: &str, key: &str) -> String {
    let marker = format!("{key}=\"");
    let mut search_from = 0;
    while let Some(relative_start) = line[search_from..].find(&marker) {
        let start = search_from + relative_start;
        let exact_key = start == 0 || line.as_bytes()[start - 1].is_ascii_whitespace();
        let value_start = start + marker.len();
        if exact_key && let Some(end) = line[value_start..].find('"') {
            return decode_lsblk_value(&line[value_start..value_start + end]);
        }
        search_from = value_start;
    }
    String::new()
}

fn decode_lsblk_value(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\'
            && index + 3 < bytes.len()
            && bytes[index + 1] == b'x'
            && let Ok(hex) = std::str::from_utf8(&bytes[index + 2..index + 4])
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            decoded.push(byte);
            index += 4;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

// Read the whole disk before opening LUKS. Removable flash drives can
// report ROTA=1, so leave ambiguous devices to Btrfs autodetection.
fn is_rotating_disk(line: &str) -> bool {
    let name = field(line, "NAME");
    field(line, "ROTA") == "1"
        && field(line, "RM") == "0"
        && !name.starts_with("mmcblk")
        && !name.starts_with("nvme")
}

fn validate_target(target_disk: &str) -> Result<bool, String> {
    let output = command_output(
        "lsblk",
        &[
            "-d",
            "-b",
            "-P",
            "--output",
            "NAME,SIZE,TYPE,ROTA,RM",
            "--noheadings",
        ],
    )
    .map_err(|_| {
        "Failed to prepare the drive: lsblk failed. The drive was not formatted.".to_string()
    })?;

    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let device = field(line, "NAME");
        let size_bytes = field(line, "SIZE").parse::<u64>().unwrap_or(0);
        if field(line, "TYPE") == "disk" && format!("/dev/{device}") == target_disk {
            if size_bytes < MIN_STORAGE_GIB * 1024 * 1024 * 1024 {
                return Err(format!(
                    "The selected drive must have at least {MIN_STORAGE_GIB} GiB of usable space."
                ));
            }
            return Ok(is_rotating_disk(line));
        }
    }
    Err("The selected installation drive is no longer available.".to_string())
}

#[derive(Default)]
struct TargetUsage {
    swap: Vec<String>,
    mounts: Vec<(String, String)>,
    layers: Vec<Layer>,
}

fn target_usage(target: &str, listing: &str) -> Result<TargetUsage, String> {
    let mut usage = TargetUsage::default();
    let mut parents = std::collections::HashMap::new();
    let mut found_target = false;
    for line in listing.lines() {
        let name = field(line, "NAME");
        let parent = field(line, "PKNAME");
        let kind = field(line, "TYPE");
        let backing = parents.get(&parent).map(String::as_str);
        let layer = match kind.as_str() {
            "disk" if name == target => {
                found_target = true;
                None
            }
            "part" if backing.is_some() => None,
            "crypt" if backing == Some("crypto_LUKS") && name.starts_with("/dev/mapper/") => {
                Some(Layer::Luks(name.clone()))
            }
            "lvm" if backing == Some("LVM2_member") && name.starts_with("/dev/mapper/") => {
                Some(Layer::LogicalVolume(name.clone()))
            }
            "raid0" | "raid1" | "raid4" | "raid5" | "raid6" | "raid10" | "linear"
                if backing == Some("linux_raid_member") && name.starts_with("/dev/md") =>
            {
                Some(Layer::Raid(name.clone()))
            }
            _ => {
                return Err(format!(
                    "Release {name} from the selected drive and try again."
                ));
            }
        };
        if let Some(layer) = layer {
            // Multi-parent devices appear once per parent. Keep the last visit
            // so reverse order releases every child before any of its parents.
            usage.layers.retain(|item| item != &layer);
            usage.layers.push(layer);
        }
        let filesystem = field(line, "FSTYPE");
        let kernel = field(line, "KNAME");
        if !kernel.is_empty() {
            parents.insert(kernel, filesystem.clone());
        }
        parents.insert(name.clone(), filesystem);
        for path in field(line, "MOUNTPOINTS").lines() {
            match path {
                "[SWAP]" => usage.swap.push(name.clone()),
                p if p == "/" || std::path::Path::new(p).starts_with("/run/archiso") => {
                    return Err("The selected drive is in use by the live system.".into());
                }
                p if p.starts_with('/') => usage.mounts.push((p.to_owned(), name.clone())),
                _ => return Err(format!("Cannot identify the mount on {name}.")),
            }
        }
    }
    if !found_target {
        return Err("The selected drive is no longer available.".into());
    }
    // In reverse path order, children precede their parent directories.
    usage.mounts.sort_unstable_by(|a, b| b.cmp(a));
    usage.mounts.dedup();
    usage.swap.sort_unstable();
    usage.swap.dedup();
    Ok(usage)
}

fn release_target(target: &str) -> Result<(), String> {
    let output = command_output(
        "lsblk",
        &[
            "-nPp",
            "-o",
            "NAME,KNAME,PKNAME,TYPE,FSTYPE,MOUNTPOINTS",
            target,
        ],
    )
    .ok()
    .filter(|out| out.status.success())
    .ok_or("Cannot inspect the selected drive.")?;
    let listing =
        std::str::from_utf8(&output.stdout).map_err(|_| "Cannot read the drive's mount paths.")?;
    let usage = target_usage(target, listing)?;
    storage::verify(listing)?;
    usage.release(run, busy::unmount)
}

impl TargetUsage {
    fn release(
        self,
        mut execute: impl FnMut(&str, &[&str]) -> Result<(), String>,
        mut unmount: impl FnMut(&str, &str) -> Result<(), String>,
    ) -> Result<(), String> {
        for name in self.swap {
            execute("swapoff", &[&name])
                .map_err(|_| format!("Could not disable swap on {name}."))?;
        }
        for (path, device) in self.mounts {
            unmount(&device, &path)?;
        }
        for layer in self.layers.iter().rev() {
            check_cancelled(&INSTALLATION_CANCEL_REQUESTED)?;
            layer.release(&mut execute)?;
        }
        Ok(())
    }
}

fn reinforce_root_labels(target_disk: &str, root_part: &str) {
    // Some tools cache partition metadata briefly after formatting. Confirm
    // both labels once udev has settled and repair either one if necessary.
    let _ = run("udevadm", &["settle"]);
    let Ok(output) = command_output("lsblk", &["-dn", "-P", "-o", "PARTLABEL,LABEL", root_part])
    else {
        return;
    };
    let line = String::from_utf8_lossy(&output.stdout);
    if field(&line, "PARTLABEL") != "Fluff Linux" {
        let _ = run(
            "parted",
            &["--script", target_disk, "name", "2", "\"Fluff Linux\""],
        );
    }
    if field(&line, "LABEL") != "Fluff Linux" {
        let _ = run("btrfs", &["filesystem", "label", root_part, "Fluff Linux"]);
    }
}

fn transaction_counter(line: &str) -> Option<(usize, usize)> {
    let mut result = None;
    let mut search_from = 0;
    while let Some(relative_close) = line[search_from..].find(')') {
        let close = search_from + relative_close;
        if let Some(relative_open) = line[search_from..close].rfind('(') {
            let open = search_from + relative_open;
            if let Some((completed, total)) = line[open + 1..close].split_once('/')
                && let (Ok(completed), Ok(total)) = (
                    completed.trim().parse::<usize>(),
                    total.trim().parse::<usize>(),
                )
                && total > 0
                && completed <= total
            {
                result = Some((completed, total));
            }
        }
        search_from = close + 1;
    }
    result
}

fn forward_progress_stream(mut stream: impl Read, sender: std::sync::mpsc::Sender<String>) {
    // Pacman redraws progress with carriage returns. Treat both carriage
    // returns and newlines as complete updates for the graphical interface.
    let mut pending = Vec::new();
    let mut buffer = [0_u8; 4096];
    loop {
        let Ok(read) = stream.read(&mut buffer) else {
            break;
        };
        if read == 0 {
            break;
        }
        for byte in &buffer[..read] {
            if *byte == b'\n' || *byte == b'\r' {
                if !pending.is_empty() {
                    let event = String::from_utf8_lossy(&pending).into_owned();
                    let _ = sender.send(event);
                    pending.clear();
                }
            } else {
                pending.push(*byte);
            }
        }
    }
    if !pending.is_empty() {
        let _ = sender.send(String::from_utf8_lossy(&pending).into_owned());
    }
}

fn transaction_error(output: &std::process::Output) -> String {
    let message = String::from_utf8_lossy(&output.stderr)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .last()
        .unwrap_or("pacman could not prepare the installation")
        .to_string();
    format!("Failed to prepare the system installation - {message}")
}

fn resolve_installation_total(
    packages: &[&str],
    cancel_requested: &AtomicBool,
) -> Result<Option<usize>, String> {
    run(
        "mkdir",
        &[
            "-p",
            "/mnt/var/lib/pacman/local",
            "/mnt/var/cache/pacman/pkg",
        ],
    )
    .map_err(|_| "Failed to prepare the system installation - mkdir failed.".to_string())?;

    let mut child = Command::new("pkexec")
        .process_group(0)
        .arg(privileged_program("pacman"))
        .args([
            "--root",
            "/mnt",
            "--config",
            "/etc/pacman.d/fluffinstall.conf",
            "--gpgdir",
            "/etc/pacman.d/gnupg",
            "-Syp",
            "--noconfirm",
            "--print-format",
            "%l",
        ])
        .args(packages)
        .env("LC_ALL", "C")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("Failed to prepare the system installation - {error}"))?;
    track_privileged_child(&child);
    let process_group_id = child.id();

    let mut stdout_reader = child.stdout.take().map(|mut stream| {
        thread::spawn(move || {
            let mut output = Vec::new();
            let _ = stream.read_to_end(&mut output);
            output
        })
    });
    let mut stderr_reader = child.stderr.take().map(|mut stream| {
        thread::spawn(move || {
            let mut output = Vec::new();
            let _ = stream.read_to_end(&mut output);
            output
        })
    });

    let status = loop {
        if cancel_requested.load(Ordering::Relaxed) {
            if force_kill_and_reap(&mut child) {
                if let Some(reader) = stdout_reader.take() {
                    let _ = reader.join();
                }
                if let Some(reader) = stderr_reader.take() {
                    let _ = reader.join();
                }
            }
            clear_tracked_child(process_group_id);
            return Err(CANCELLED_MESSAGE.to_string());
        }

        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => thread::sleep(Duration::from_millis(100)),
            Err(error) => {
                force_kill_and_reap(&mut child);
                clear_tracked_child(process_group_id);
                return Err(format!(
                    "Failed to prepare the system installation - {error}"
                ));
            }
        }
    };
    clear_tracked_child(process_group_id);

    let output = std::process::Output {
        status,
        stdout: stdout_reader
            .and_then(|reader| reader.join().ok())
            .unwrap_or_default(),
        stderr: stderr_reader
            .and_then(|reader| reader.join().ok())
            .unwrap_or_default(),
    };

    if !output.status.success() {
        return Err(transaction_error(&output));
    }

    let targets = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| line.contains(".pkg.tar.") && !line.ends_with(".sig"))
        .map(str::to_string)
        .collect::<std::collections::HashSet<_>>();

    if targets.is_empty() {
        Ok(None)
    } else {
        Ok(Some(targets.len()))
    }
}

fn installed_package_count(log_path: &str) -> usize {
    fs::read_to_string(log_path)
        .map(|log| {
            log.lines()
                .filter(|line| line.contains("[ALPM] installed "))
                .count()
        })
        .unwrap_or(0)
}

fn is_installation_counter(line: &str) -> bool {
    let line = line.to_ascii_lowercase();
    ["installing", "upgrading", "downgrading", "reinstalling"]
        .iter()
        .any(|operation| line.contains(operation))
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn verification_stage(
    line: &str,
) -> Option<(&'static str, &'static str, i32, i32, Option<(usize, usize)>)> {
    let line = line.to_ascii_lowercase();
    [
        (
            "checking keys in keyring",
            (
                "Loading system files...",
                "system files loaded",
                24,
                26,
                None,
            ),
        ),
        (
            "checking package integrity",
            (
                "Verifying system files...",
                "system files verified",
                26,
                30,
                Some((1, 2)),
            ),
        ),
        (
            "loading package files",
            (
                "Verifying system files...",
                "system files verified",
                30,
                35,
                Some((2, 2)),
            ),
        ),
    ]
    .into_iter()
    .filter_map(|(phrase, stage)| line.rfind(phrase).map(|position| (position, stage)))
    .max_by_key(|(position, _)| *position)
    .map(|(_, stage)| stage)
}

fn force_kill_process_group(process_group_id: u32) {
    let negative_process_group_id = format!("-{process_group_id}");
    let _ = Command::new("pkexec")
        .arg(privileged_program("kill"))
        .args(["-KILL", "--", &negative_process_group_id])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    // Keep a recursive fallback for an older child that was not started in a
    // dedicated process group. New installation commands use the group kill.
    const KILL_TREE_SCRIPT: &str = r#"
kill_tree() {
    process_id="$1"
    children="$(cat "/proc/$process_id/task/$process_id/children" 2>/dev/null)" || children=""
    for child_id in $children; do
        kill_tree "$child_id"
    done
    kill -KILL "$process_id" 2>/dev/null || true
}
kill_tree "$1"
"#;
    let root_pid = process_group_id.to_string();

    let _ = Command::new("pkexec")
        .arg(privileged_program("sh"))
        .args(["-c", KILL_TREE_SCRIPT, "fluffinstall-cancel", &root_pid])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn force_kill_and_reap(child: &mut std::process::Child) -> bool {
    for _ in 0..3 {
        force_kill_process_group(child.id());
        let _ = child.kill();

        for _ in 0..10 {
            if child.try_wait().is_ok_and(|status| status.is_some()) {
                return true;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
    false
}

fn install_packages(
    callback: &mut impl FnMut(Progress),
    cancel_requested: &AtomicBool,
) -> Result<(), String> {
    let packages = PACKAGE_LIST.split_whitespace().collect::<Vec<_>>();
    let mut total = resolve_installation_total(&packages, cancel_requested)?.unwrap_or(0);
    let initial_detail = if total > 0 {
        format!("0 / {total} system files loaded")
    } else {
        "Preparing system installation...".to_string()
    };
    report_with_detail(
        callback,
        24,
        0,
        total as i32,
        "Loading system files...",
        &initial_detail,
    );
    // Pacman output differs slightly between releases. The visible counter
    // uses both terminal output and package logs, then keeps the largest value.
    let target_log_baseline = installed_package_count("/mnt/var/log/pacman.log");
    let host_log_baseline = installed_package_count("/var/log/pacman.log");

    let mut pacstrap_arguments = vec![
        privileged_program("pacstrap"),
        "-C".to_string(),
        "/etc/pacman.d/fluffinstall.conf".to_string(),
        "-K".to_string(),
        "/mnt".to_string(),
    ];
    pacstrap_arguments.extend(packages.iter().map(|package| package.to_string()));
    let pacstrap_command = pacstrap_arguments
        .iter()
        .map(|argument| shell_quote(argument))
        .collect::<Vec<_>>()
        .join(" ");

    let mut child = Command::new("pkexec")
        .process_group(0)
        .arg(privileged_program("script"))
        .args([
            "--quiet",
            "--return",
            "--flush",
            "--command",
            &pacstrap_command,
            "/dev/null",
        ])
        .env("LC_ALL", "C")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("Failed to initiate system installation - {error}"))?;
    track_privileged_child(&child);
    let process_group_id = child.id();

    let (sender, receiver) = std::sync::mpsc::channel::<String>();
    if let Some(stdout) = child.stdout.take() {
        let stdout_sender = sender.clone();
        thread::spawn(move || forward_progress_stream(stdout, stdout_sender));
    }
    if let Some(stderr) = child.stderr.take() {
        let stderr_sender = sender.clone();
        thread::spawn(move || forward_progress_stream(stderr, stderr_sender));
    }
    drop(sender);

    let mut output_completed = 0;
    let mut visible_completed = 0;
    let mut visible_overall = 24;
    let mut visible_verification_status = "Loading system files...";
    let mut pacstrap_failure_detail = None;
    let status = loop {
        if cancel_requested.load(Ordering::Relaxed) {
            force_kill_and_reap(&mut child);
            clear_tracked_child(process_group_id);
            return Err(CANCELLED_MESSAGE.to_string());
        }

        match receiver.recv_timeout(Duration::from_millis(100)) {
            Ok(line) => {
                let trimmed_line = line.trim();
                if !trimmed_line.is_empty()
                    && (trimmed_line.to_ascii_lowercase().contains("error:")
                        || trimmed_line.to_ascii_lowercase().contains("failed"))
                {
                    pacstrap_failure_detail = Some(trimmed_line.to_string());
                }
                if let Some((status, counter_label, phase_start, phase_end, verification_pass)) =
                    verification_stage(&line)
                {
                    if let Some((completed, reported_total)) = transaction_counter(&line) {
                        let verification_overall = phase_start
                            + (completed * (phase_end - phase_start) as usize / reported_total)
                                as i32;
                        visible_overall = visible_overall.max(verification_overall);
                        visible_verification_status = status;
                        let detail = match verification_pass {
                            Some((pass, pass_total)) => format!(
                                "Pass {pass} of {pass_total}\n{completed} / {reported_total} {counter_label}"
                            ),
                            None => format!("{completed} / {reported_total} {counter_label}"),
                        };
                        report_with_detail(
                            callback,
                            visible_overall,
                            completed as i32,
                            reported_total as i32,
                            status,
                            &detail,
                        );
                    } else if status != visible_verification_status {
                        visible_verification_status = status;
                        let detail = if total > 0 {
                            match verification_pass {
                                Some((pass, pass_total)) => format!(
                                    "Pass {pass} of {pass_total}\n0 / {total} {counter_label}"
                                ),
                                None => format!("0 / {total} {counter_label}"),
                            }
                        } else {
                            "Preparing system installation...".to_string()
                        };
                        report_with_detail(
                            callback,
                            visible_overall,
                            0,
                            total as i32,
                            status,
                            &detail,
                        );
                    }
                } else if let Some((completed, reported_total)) = transaction_counter(&line)
                    && is_installation_counter(&line)
                {
                    output_completed = output_completed.max(completed);
                    if reported_total > 0 {
                        total = reported_total;
                    }
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                thread::sleep(Duration::from_millis(100));
            }
        }

        let target_log_completed =
            installed_package_count("/mnt/var/log/pacman.log").saturating_sub(target_log_baseline);
        let host_log_completed =
            installed_package_count("/var/log/pacman.log").saturating_sub(host_log_baseline);
        let completed = output_completed
            .max(target_log_completed)
            .max(host_log_completed);
        if total > 0 && completed != visible_completed {
            let completed = completed.min(total);
            visible_completed = completed;
            visible_overall = visible_overall.max(35 + (completed * 43 / total) as i32);
            report(
                callback,
                visible_overall,
                completed as i32,
                total as i32,
                "Installing system files...",
            );
        }

        if let Some(status) = child
            .try_wait()
            .map_err(|error| format!("Failed to install system files, pacstrap failed - {error}"))?
        {
            clear_tracked_child(process_group_id);
            break status;
        }
    };

    if !status.success() {
        return Err(match pacstrap_failure_detail {
            Some(detail) => format!("Failed to install system files, pacstrap failed - {detail}"),
            None => "Failed to install system files, pacstrap failed.".to_string(),
        });
    }
    report(
        callback,
        78,
        total as i32,
        total as i32,
        "Installing system files...",
    );
    Ok(())
}

#[derive(Default)]
struct UpdateProtocolState {
    final_code: Option<i64>,
    protocol_error: Option<String>,
    failure_message: Option<String>,
    failed_phase: Option<String>,
    install_started: bool,
}

fn update_failure_is_fatal(state: &UpdateProtocolState) -> bool {
    match state.failed_phase.as_deref() {
        Some("installing") => true,
        Some(_) => false,
        None => state.install_started,
    }
}

fn update_progress_presentation(event: &serde_json::Value, progress: i32) -> (String, String) {
    let state = &event["state"];
    let display = &event["display"];
    match state["phase"].as_str().unwrap_or("starting") {
        "downloading" => {
            let mut detail = format!("{progress}%");
            let downloaded = display["downloadedSize"].as_str().unwrap_or("");
            let total = display["totalDownloadSize"].as_str().unwrap_or("");
            let speed = state["speed"].as_str().unwrap_or("");
            if !downloaded.is_empty() && !total.is_empty() {
                detail.push_str(&format!(" - {downloaded} / {total}"));
            }
            if !speed.is_empty() {
                detail.push_str(&format!(" - {speed}"));
            }
            ("Downloading updates...".to_string(), detail)
        }
        "installing" => (
            "Installing updates...".to_string(),
            format!(
                "{} / {}",
                state["completed_packages"].as_u64().unwrap_or(0),
                state["total_packages"].as_u64().unwrap_or(0)
            ),
        ),
        "complete" => (
            "Finishing system updates...".to_string(),
            "100%".to_string(),
        ),
        "failed" => (
            "Updating system...".to_string(),
            display["errorMessage"]
                .as_str()
                .unwrap_or("The system update failed.")
                .to_string(),
        ),
        _ => ("Preparing system updates...".to_string(), String::new()),
    }
}

fn handle_update_protocol_line(
    line: &str,
    state: &mut UpdateProtocolState,
    callback: &mut impl FnMut(Progress),
) {
    let event = match serde_json::from_str::<serde_json::Value>(line) {
        Ok(event) => event,
        Err(error) => {
            state.protocol_error = Some(format!("invalid progress data: {error}"));
            return;
        }
    };

    if event["protocol"].as_u64() != Some(1) {
        state.protocol_error = Some("unsupported update progress protocol".to_string());
        return;
    }
    if let Some(failed_phase) = event["state"]["failed_phase"].as_str() {
        state.failed_phase = Some(failed_phase.to_string());
    }

    match event["event"].as_str() {
        Some("progress") => {
            let progress = event["state"]["progress"]
                .as_f64()
                .unwrap_or(0.0)
                .clamp(0.0, 100.0)
                .round() as i32;
            let phase = event["state"]["phase"].as_str().unwrap_or("starting");
            if phase == "installing" {
                state.install_started = true;
            }
            let (status, detail) = update_progress_presentation(&event, progress);
            if phase == "failed" {
                state.failure_message = Some(detail.clone());
            }
            report_update(callback, progress, phase, &status, &detail);
        }
        Some("finished") => {
            state.final_code = event["code"].as_i64();
            if event["code"].as_i64() != Some(0) {
                state.failure_message = event["detail"]
                    .as_str()
                    .map(str::to_string)
                    .or_else(|| {
                        event["display"]["errorMessage"]
                            .as_str()
                            .map(str::to_string)
                    })
                    .or_else(|| state.failure_message.clone());
            }
        }
        Some(other) => {
            state.protocol_error = Some(format!("unexpected update event: {other}"));
        }
        None => {
            state.protocol_error = Some("update event type is missing".to_string());
        }
    }
}

fn run_system_update(callback: &mut impl FnMut(Progress)) -> Result<(), String> {
    report_update(callback, 0, "starting", "Preparing system updates...", "");

    let mut child = match Command::new("pkexec")
        .arg(FLU_WORKER_PATH)
        .args(["--installer", "--target-root", "/mnt"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            let reason = format!("The updater could not be started: {error}");
            report_skipped_update(callback, &reason);
            return Ok(());
        }
    };

    let (sender, receiver) = std::sync::mpsc::channel::<Result<String, String>>();
    let stdout_reader = child.stdout.take().map(|stdout| {
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let event = line.map_err(|error| error.to_string());
                if sender.send(event).is_err() {
                    break;
                }
            }
        })
    });
    let stderr_reader = child.stderr.take().map(|mut stderr| {
        thread::spawn(move || {
            let mut output = String::new();
            let _ = stderr.read_to_string(&mut output);
            output
        })
    });

    let mut protocol = UpdateProtocolState::default();
    let exit_status = loop {
        match receiver.recv_timeout(Duration::from_millis(100)) {
            Ok(Ok(line)) if !line.trim().is_empty() => {
                handle_update_protocol_line(&line, &mut protocol, callback);
            }
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                protocol.protocol_error = Some(format!("could not read progress data: {error}"));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                thread::sleep(Duration::from_millis(50));
            }
        }

        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let reason = format!("Could not monitor the updater: {error}");
                if update_failure_is_fatal(&protocol) {
                    return Err(format!("Failed to update installed system - {reason}"));
                }
                report_skipped_update(callback, &reason);
                return Ok(());
            }
        }
    };

    if let Some(reader) = stdout_reader {
        let _ = reader.join();
    }
    while let Ok(event) = receiver.try_recv() {
        match event {
            Ok(line) if !line.trim().is_empty() => {
                handle_update_protocol_line(&line, &mut protocol, callback);
            }
            Ok(_) => {}
            Err(error) => {
                protocol.protocol_error = Some(format!("could not read progress data: {error}"));
            }
        }
    }

    let stderr = stderr_reader
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default();
    let stderr_detail = stderr
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .map(str::to_string);

    if exit_status.success() && protocol.final_code == Some(0) && protocol.protocol_error.is_none()
    {
        return Ok(());
    }

    let failure_is_fatal = update_failure_is_fatal(&protocol);
    let reason = protocol
        .protocol_error
        .or(protocol.failure_message)
        .or(stderr_detail)
        .unwrap_or_else(|| {
            if protocol.final_code.is_none() {
                "the updater exited without a successful final event".to_string()
            } else {
                "the updater reported a failure".to_string()
            }
        });
    if failure_is_fatal {
        Err(format!("Failed to update installed system - {reason}"))
    } else {
        report_skipped_update(callback, &reason);
        Ok(())
    }
}

fn set_password(username: &str, password: &str) -> Result<(), String> {
    let mut child = Command::new("pkexec")
        .process_group(0)
        .arg(privileged_program("arch-chroot"))
        .arg("/mnt")
        .arg("chpasswd")
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|_| "Failed to configure system - chpasswd failed.".to_string())?;
    child
        .stdin
        .as_mut()
        .ok_or_else(|| "Failed to configure system - chpasswd failed.".to_string())?
        .write_all(format!("{username}:{password}\n").as_bytes())
        .map_err(|_| "Failed to configure system - chpasswd failed.".to_string())?;
    if wait_for_privileged_child(&mut child)
        .map_err(|_| "Failed to configure system - chpasswd failed.".to_string())?
        .success()
    {
        Ok(())
    } else {
        Err("Failed to configure system - chpasswd failed.".to_string())
    }
}

const NON_LOCALE_CONFIGURATION_OPERATIONS: usize = 67;

struct ConfigurationProgress {
    completed: usize,
    total: usize,
}

impl ConfigurationProgress {
    fn report(&self, callback: &mut impl FnMut(Progress)) {
        let (overall, configuration_percent) = if self.total > 0 {
            let completed = self.completed.min(self.total);
            (
                78 + (completed * 17 / self.total) as i32,
                completed * 100 / self.total,
            )
        } else {
            (78, 0)
        };
        report_with_detail(
            callback,
            overall,
            self.completed as i32,
            self.total as i32,
            "Configuring system...",
            &format!("{configuration_percent}% complete"),
        );
    }

    fn complete(&mut self, callback: &mut impl FnMut(Progress)) {
        self.completed = self.completed.saturating_add(1);
        self.report(callback);
    }
}

fn enable_all_utf8_locales(
    callback: &mut impl FnMut(Progress),
    progress: &mut ConfigurationProgress,
) -> Result<(), String> {
    // FluffSetup may choose any language or regional format on first boot.
    // Enable every UTF8 locale while the glibc-locales package provides the
    // precompiled locale data.
    run(
        "arch-chroot",
        &[
            "/mnt",
            "sh",
            "-c",
            r#"sed -E -i 's/^#[[:space:]]*([[:alnum:]_@.-]+[[:space:]]+UTF-8[[:space:]]*)$/\1/' /etc/locale.gen"#,
        ],
    )
    .map_err(|_| "Failed to configure system - locale configuration failed.".to_string())?;
    progress.complete(callback);
    Ok(())
}

fn sync_and_unmount_target() {
    // A failed installation still needs a best effort cleanup before the
    // error is shown. Repeated normal unmounts give processes time to exit.
    let _ = run_cleanup("pkill", &["-KILL", "gpg-agent"]);
    let _ = run_cleanup("sync", &[]);
    for _ in 0..10 {
        if Command::new("pkexec")
            .arg(privileged_program("umount"))
            .args(["-R", "/mnt"])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
        {
            return;
        }
        thread::sleep(Duration::from_secs(1));
    }
}

fn finalize_target() -> Result<(), String> {
    let _ = run("pkill", &["-KILL", "gpg-agent"]);
    run("sync", &[])?;
    for _ in 0..10 {
        match run("umount", &["-R", "/mnt"]) {
            Ok(()) => return Ok(()),
            Err(error) if error == CANCELLED_MESSAGE => return Err(error),
            Err(_) => thread::sleep(Duration::from_secs(1)),
        }
    }
    Ok(())
}

fn cancel_and_unmount_target() {
    // Cancellation favors speed. Active work is already killed, so a single
    // forced recursive unmount is safer than leaving the target attached.
    let _ = run_cleanup("pkill", &["-KILL", "gpg-agent"]);
    let _ = Command::new("pkexec")
        .arg(privileged_program("umount"))
        .args(["-Rlf", "/mnt"])
        .stderr(Stdio::null())
        .status();
}

fn cancel_with_cleanup_if_requested(
    cancel_requested: &AtomicBool,
    swap_file: &str,
) -> Result<(), String> {
    if cancel_requested.load(Ordering::Relaxed) {
        stop_tracking_for_cleanup();
        let _ = run_cleanup("swapoff", &[swap_file]);
        cancel_and_unmount_target();
        INSTALLATION_CANCEL_REQUESTED.store(false, Ordering::Release);
        Err(CANCELLED_MESSAGE.to_string())
    } else {
        Ok(())
    }
}

pub fn install(
    target_disk: &str,
    hostname: &str,
    install_updates: bool,
    encryption: encryption::Request,
    cancel_requested: &AtomicBool,
    mut callback: impl FnMut(Progress),
) -> Result<(), String> {
    let part_suffix = if target_disk.contains("nvme") || target_disk.contains("mmcblk") {
        "p"
    } else {
        ""
    };
    let boot_part = format!("{target_disk}{part_suffix}1");
    let root_part = format!("{target_disk}{part_suffix}2");
    let swap_file = "/mnt/swap/swapfile";
    begin_cancellable_installation(cancel_requested.load(Ordering::Acquire));

    // Before formatting, failures can return directly because the selected
    // drive has not been changed or mounted by this installer.
    macro_rules! preinstallation_operation {
        ($operation:expr) => {{
            let operation_result = $operation;
            if cancel_requested.load(Ordering::Relaxed)
                || operation_result
                    .as_ref()
                    .is_err_and(|error| error == CANCELLED_MESSAGE)
            {
                finish_cancellable_installation();
                return Err(CANCELLED_MESSAGE.to_string());
            }
            match operation_result {
                Ok(value) => value,
                Err(error) => {
                    finish_cancellable_installation();
                    return Err(error);
                }
            }
        }};
    }

    // Once drive work begins, every exit path disables the target swapfile and
    // unmounts the target. Cancellation uses forced cleanup while other failures
    // sync first.
    macro_rules! installation_operation {
        ($operation:expr) => {{
            let operation_result = $operation;
            if cancel_requested.load(Ordering::Relaxed)
                || operation_result
                    .as_ref()
                    .is_err_and(|error| error == CANCELLED_MESSAGE)
            {
                stop_tracking_for_cleanup();
                let _ = run_cleanup("swapoff", &[swap_file]);
                cancel_and_unmount_target();
                INSTALLATION_CANCEL_REQUESTED.store(false, Ordering::Release);
                return Err(CANCELLED_MESSAGE.to_string());
            }
            match operation_result {
                Ok(value) => value,
                Err(error) => {
                    stop_tracking_for_cleanup();
                    let _ = run_cleanup("swapoff", &[swap_file]);
                    sync_and_unmount_target();
                    INSTALLATION_CANCEL_REQUESTED.store(false, Ordering::Release);
                    return Err(error);
                }
            }
        }};
    }

    let hdd = preinstallation_operation!(validate_target(target_disk));
    let mut volume = preinstallation_operation!(encryption.prepare());
    preinstallation_operation!(validate_fluffsetup_session_files());
    if install_updates {
        preinstallation_operation!(validate_system_update_files());
    }
    preinstallation_operation!(check_cancelled(cancel_requested));

    report(&mut callback, 2, 0, 0, "Preparing...");
    preinstallation_operation!(release_target(target_disk).map_err(|error| {
        format!("Failed to prepare the drive. {error} The drive was not formatted.")
    }));
    preinstallation_operation!(check_cancelled(cancel_requested));

    // Keep swap inside the Btrfs filesystem so it can be resized without
    // repartitioning the drive. The separate subvolume also keeps it out of
    // future root snapshots.
    preinstallation_operation!(format_drive("wipefs", &["--all", target_disk]));
    installation_operation!(format_drive(
        "parted",
        &["--script", target_disk, "mklabel", "gpt"]
    ));
    installation_operation!(format_drive(
        "parted",
        &[
            "--script",
            target_disk,
            "mkpart",
            "primary",
            "fat32",
            "1MiB",
            "1GiB",
        ],
    ));
    installation_operation!(format_drive(
        "parted",
        &["--script", target_disk, "set", "1", "esp", "on"],
    ));
    installation_operation!(format_drive(
        "parted",
        &["--script", target_disk, "name", "1", BOOT_LABEL]
    ));
    installation_operation!(format_drive(
        "parted",
        &[
            "--script",
            target_disk,
            "mkpart",
            "primary",
            "btrfs",
            "1GiB",
            "100%",
        ],
    ));
    installation_operation!(format_drive(
        "parted",
        &["--script", target_disk, "name", "2", "\"Fluff Linux\""],
    ));

    installation_operation!(format_drive("wipefs", &["-a", &boot_part]));
    installation_operation!(format_drive("wipefs", &["-a", &root_part]));
    report(&mut callback, 14, 0, 0, "Formatting drive...");
    installation_operation!(format_drive(
        "mkfs.fat",
        &["-F32", "-n", BOOT_LABEL, &boot_part]
    ));
    let root_part = if let Some(volume) = &mut volume {
        installation_operation!(volume.format_and_open(&root_part, &encryption))
    } else {
        root_part
    };
    drop(encryption);
    let mut mkfs_args = vec!["-f", "-L", "Fluff Linux"];
    let mount_options = if hdd {
        mkfs_args.extend(["-d", "single", "-m", "dup"]);
        "compress=zstd:3,noatime,nossd"
    } else {
        "compress=zstd,noatime"
    };
    mkfs_args.push(&root_part);
    installation_operation!(format_drive("mkfs.btrfs", &mkfs_args));
    if volume.is_none() {
        reinforce_root_labels(target_disk, &root_part);
    }
    installation_operation!(format_drive(
        "mount",
        &["-o", mount_options, &root_part, "/mnt"],
    ));
    installation_operation!(format_drive("btrfs", &["subvolume", "create", "/mnt/swap"],));
    installation_operation!(format_drive(
        "btrfs",
        &["filesystem", "mkswapfile", "--size", "4G", swap_file,],
    ));
    installation_operation!(format_drive("mount", &["--mkdir", &boot_part, "/mnt/boot"]));
    installation_operation!(format_drive("swapon", &[swap_file]));

    report(&mut callback, 24, 0, 0, "Installing system files...");
    installation_operation!(install_packages(&mut callback, cancel_requested));
    cancel_with_cleanup_if_requested(cancel_requested, swap_file)?;

    let mut configuration_progress = ConfigurationProgress {
        completed: 0,
        total: NON_LOCALE_CONFIGURATION_OPERATIONS + 1 + usize::from(volume.is_some()),
    };
    configuration_progress.report(&mut callback);

    macro_rules! config_operation {
        ($operation:expr) => {{
            let operation_result = $operation;
            installation_operation!(operation_result);
            configuration_progress.complete(&mut callback);
        }};
    }

    config_operation!(run("cp", &["/etc/motd", "/mnt/etc/"]));
    config_operation!(run("cp", &["/etc/issue", "/mnt/etc/"]));
    config_operation!(run("cp", &["-r", "/etc/skel", "/mnt/etc/"]));
    config_operation!(run("cp", &["/etc/nanorc", "/mnt/etc/"]));
    config_operation!(run("cp", &["/etc/pacman.conf", "/mnt/etc/"]));
    config_operation!(run(
        "cp",
        &["/etc/pacman.d/mirrorlist", "/mnt/etc/pacman.d/mirrorlist"],
    ));
    config_operation!(run("cp", &["/etc/locale.conf", "/mnt/etc/"]));
    config_operation!(run(
        "cp",
        &[
            "/etc/security/faillock.conf",
            "/mnt/etc/security/faillock.conf",
        ],
    ));
    installation_operation!(enable_all_utf8_locales(
        &mut callback,
        &mut configuration_progress,
    ));

    config_operation!(run(
        "cp",
        &[
            "/etc/fonts/conf.d/99-emoji-fallback.conf",
            "/mnt/etc/fonts/conf.d/",
        ],
    ));
    config_operation!(run("mkdir", &["-p", "/mnt/etc/FLLM"]));
    config_operation!(run(
        "cp",
        &[
            "/usr/lib/fluffinstall/flufflinuxlogin-etc/flufflinux.conf",
            "/mnt/etc/FLLM",
        ],
    ));
    config_operation!(run(
        "cp",
        &[
            "/usr/lib/fluffinstall/flufflinuxlogin-etc/FLLM.conf",
            "/mnt/etc/FLLM.conf",
        ],
    ));
    config_operation!(run(
        "install",
        &[
            "-Dm644",
            FLUFFSETUP_DESKTOP_SOURCE,
            "/mnt/usr/share/wayland-sessions/fluffsetup.desktop",
        ],
    ));
    config_operation!(run(
        "install",
        &[
            "-Dm755",
            FLUFFSETUP_SESSION_SOURCE,
            "/mnt/usr/lib/fluffsetup/fluffsetup-session",
        ],
    ));
    config_operation!(run(
        "install",
        &[
            "-Dm755",
            FLUFFSETUP_BINARY_SOURCE,
            "/mnt/usr/bin/fluffsetup",
        ],
    ));
    config_operation!(run("mkdir", &["-p", "/mnt/var/lib/FLLM"]));
    config_operation!(run(
        "cp",
        &[
            "-r",
            "/usr/lib/fluffinstall/flufflinuxlogin/.",
            "/mnt/var/lib/FLLM/",
        ],
    ));
    config_operation!(run(
        "arch-chroot",
        &[
            "/mnt",
            "chown",
            "-R",
            "flufflinuxlogin:flufflinuxlogin",
            "/var/lib/FLLM",
        ],
    ));
    config_operation!(run(
        "ln",
        &["-sf", "/usr/share/zoneinfo/UTC", "/mnt/etc/localtime"],
    ));
    config_operation!(run(
        "cp",
        &[
            "/usr/lib/firefox/distribution/policies.json",
            "/mnt/usr/lib/firefox/distribution/",
        ],
    ));

    config_operation!(run("cp", &["-r", "/etc/getwine", "/mnt/etc/"]));
    config_operation!(run("cp", &["/usr/bin/getwine", "/mnt/usr/bin"]));
    config_operation!(run(
        "arch-chroot",
        &["/mnt", "chmod", "+x", "/usr/bin/getwine"]
    ));
    config_operation!(run(
        "cp",
        &[
            "/etc/getwine/getwine.desktop",
            "/mnt/usr/share/applications",
        ],
    ));
    config_operation!(run(
        "arch-chroot",
        &[
            "/mnt",
            "chmod",
            "+x",
            "/usr/share/applications/getwine.desktop",
        ],
    ));

    config_operation!(write_target_fstab());
    config_operation!(run(
        "sh",
        &["-c", "arch-chroot /mnt fc-cache -fv 2>/dev/null"]
    ));

    cancel_with_cleanup_if_requested(cancel_requested, swap_file)?;
    config_operation!(run("cp", &[GRUB_CONFIG_SOURCE, "/mnt/etc/default/grub"]));
    config_operation!(run("cp", &[GRUB_LINUX_SOURCE, "/mnt/etc/grub.d/10_linux"]));
    config_operation!(run(
        "arch-chroot",
        &["/mnt", "plymouth-set-default-theme", "FluffLinux"],
    ));
    config_operation!(ensure_target_plymouth_configuration());
    config_operation!(verify_plymouth_configuration());
    if let Some(volume) = &volume {
        config_operation!(volume.configure_boot());
    }
    config_operation!(run("arch-chroot", &["/mnt", "mkinitcpio", "-P"]));
    config_operation!(run_bootloader(
        "arch-chroot",
        &[
            "/mnt",
            "grub-install",
            "--target=x86_64-efi",
            "--efi-directory=/boot",
            "--removable",
            "--boot-directory=/boot",
        ],
    ));
    config_operation!(run_bootloader(
        "arch-chroot",
        &["/mnt", "grub-mkconfig", "-o", "/boot/grub/grub.cfg"],
    ));

    cancel_with_cleanup_if_requested(cancel_requested, swap_file)?;
    config_operation!(run(
        "sh",
        &["-c", &format!("echo \"{hostname}\" > /mnt/etc/hostname")],
    ));
    let username = "fluffsetup";
    config_operation!(run(
        "arch-chroot",
        &["/mnt", "usermod", "-s", "/bin/zsh", "root"],
    ));
    config_operation!(run(
        "arch-chroot",
        &[
            "/mnt", "useradd", "-m", "-G", "wheel", "-s", "/bin/zsh", username,
        ],
    ));
    config_operation!(run(
        "arch-chroot",
        &[
            "/mnt",
            "sed",
            "-i",
            "s/^# %wheel ALL=(ALL:ALL) ALL/%wheel ALL=(ALL:ALL) ALL/",
            "/etc/sudoers",
        ],
    ));
    config_operation!(run(
        "arch-chroot",
        &[
            "/mnt",
            "sh",
            "-c",
            "echo 'Defaults env_keep += \"VISUAL EDITOR\"' >> /etc/sudoers",
        ],
    ));
    config_operation!(run(
        "arch-chroot",
        &[
            "/mnt",
            "sh",
            "-c",
            &format!(
                "install -d -m 0750 /etc/sudoers.d && printf '%s\\n' 'fluffsetup ALL=(ALL:ALL) NOPASSWD: ALL' > {FLUFFSETUP_SUDOERS_PATH} && chmod 0440 {FLUFFSETUP_SUDOERS_PATH} && visudo -cf /etc/sudoers"
            ),
        ],
    ));
    config_operation!(set_password(username, "fluff"));
    config_operation!(run(
        "arch-chroot",
        &["/mnt", "systemctl", "mask", "systemd-firstboot.service"],
    ));
    config_operation!(run(
        "arch-chroot",
        &["/mnt", "systemctl", "enable", "fllm.service"],
    ));
    config_operation!(run(
        "arch-chroot",
        &["/mnt", "systemctl", "enable", "NetworkManager"],
    ));
    config_operation!(run(
        "arch-chroot",
        &[
            "/mnt",
            "ln",
            "-sf",
            "/run/NetworkManager/resolv.conf",
            "/etc/resolv.conf",
        ],
    ));
    config_operation!(run(
        "arch-chroot",
        &["/mnt", "systemctl", "enable", "bluetooth"]
    ));
    config_operation!(run("arch-chroot", &["/mnt", "systemctl", "enable", "tlp"]));
    config_operation!(run(
        "arch-chroot",
        &["/mnt", "systemctl", "enable", "fstrim.timer"],
    ));
    config_operation!(run("arch-chroot", &["/mnt", "systemctl", "enable", "cups"]));
    config_operation!(run(
        "arch-chroot",
        &["/mnt", "systemctl", "enable", "avahi-daemon"],
    ));
    config_operation!(run(
        "arch-chroot",
        &["/mnt", "systemctl", "enable", "thermald.service"],
    ));
    config_operation!(run(
        "arch-chroot",
        &["/mnt", "systemctl", "enable", "systemd-timesyncd"],
    ));
    config_operation!(run(
        "arch-chroot",
        &["/mnt", "systemctl", "enable", "cronie"]
    ));

    config_operation!(run(
        "arch-chroot",
        &["/mnt", "systemctl", "enable", "libvirtd"]
    ));
    config_operation!(run(
        "arch-chroot",
        &["/mnt", "systemctl", "enable", "virtqemud"]
    ));
    config_operation!(run(
        "arch-chroot",
        &["/mnt", "systemctl", "enable", "virtstoraged"],
    ));
    config_operation!(run(
        "arch-chroot",
        &["/mnt", "systemctl", "enable", "virtnetworkd"],
    ));
    config_operation!(run(
        "arch-chroot",
        &["/mnt", "systemctl", "enable", "virtlogd"]
    ));
    config_operation!(run(
        "arch-chroot",
        &["/mnt", "systemctl", "enable", "virtlockd"]
    ));
    config_operation!(run(
        "arch-chroot",
        &["/mnt", "systemctl", "enable", "virtnodedevd"],
    ));
    config_operation!(run(
        "arch-chroot",
        &["/mnt", "systemctl", "enable", "virtsecretd"],
    ));
    cancel_with_cleanup_if_requested(cancel_requested, swap_file)?;
    if install_updates {
        // FLU owns this transaction until its final event and process exit.
        // Do not expose FluffInstall's process-killing cancellation path while
        // Pacman may be applying updates to the target.
        stop_tracking_for_cleanup();
        cancel_requested.store(false, Ordering::Relaxed);
        INSTALLATION_CANCEL_REQUESTED.store(false, Ordering::Release);
        let update_result = run_system_update(&mut callback);
        cancel_requested.store(false, Ordering::Relaxed);
        INSTALLATION_CANCEL_REQUESTED.store(false, Ordering::Release);
        INSTALLATION_CANCELLABLE.store(true, Ordering::Release);
        installation_operation!(update_result);
    }
    installation_operation!(run("swapoff", &[swap_file]));
    report(&mut callback, 98, 0, 0, "Finalizing installation...");
    installation_operation!(finalize_target());
    if let Some(volume) = &mut volume {
        installation_operation!(volume.close());
    }
    cancel_with_cleanup_if_requested(cancel_requested, swap_file)?;
    finish_cancellable_installation();
    report(&mut callback, 100, 0, 0, "Installation complete");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        UpdateProtocolState, configuration_assignment_contains, decode_lsblk_value,
        ensure_grub_splash, ensure_mkinitcpio_plymouth, field, handle_update_protocol_line,
        transaction_counter, update_failure_is_fatal, verification_stage,
    };

    #[test]
    fn fstab_keeps_only_installer_swap() {
        let mounts = "UUID=root / btrfs noatime,nossd 0 0\nUUID=esp /boot vfat defaults 0 2\n";
        let swaps = "# /dev/sdb1\nUUID=foreign\tnone\tswap\tdefaults 0 0\n/dev/zram0 none swap pri=100 0 0\n/other/swap none swap defaults 0 0\n/swap/swapfile none swap defaults 0 0\n";
        let expected = format!("{mounts}/swap/swapfile none swap defaults 0 0\n");
        for input in [
            mounts.to_string(),
            format!("{mounts}{swaps}"),
            expected.clone(),
        ] {
            assert_eq!(super::target_fstab(&input).unwrap(), expected);
        }
        assert!(super::target_fstab(swaps).is_err());
        assert!(super::target_fstab("").is_err());
    }

    #[test]
    fn hdd_policy_requires_a_fixed_rotating_disk() {
        for (line, expected) in [
            (r#"NAME="sda" ROTA="1" RM="0""#, true),
            (r#"NAME="sdb" ROTA="1" RM="0" TRAN="usb""#, true),
            (r#"NAME="sda" ROTA="0" RM="0""#, false),
            (r#"NAME="sda" ROTA="1" RM="1""#, false),
            (r#"NAME="mmcblk0" ROTA="1" RM="0""#, false),
            (r#"NAME="nvme0n1" ROTA="1" RM="0""#, false),
            (r#"NAME="sda" RM="0""#, false),
        ] {
            assert_eq!(super::is_rotating_disk(line), expected, "{line}");
        }
    }

    #[test]
    fn release_idle_luks_mapping_after_desktop_unmount() {
        let listing = r#"NAME="/dev/sda" PKNAME="" TYPE="disk" FSTYPE="" MOUNTPOINTS=""
NAME="/dev/sda2" PKNAME="/dev/sda" TYPE="part" FSTYPE="crypto_LUKS" MOUNTPOINTS=""
NAME="/dev/mapper/luks-example" PKNAME="/dev/sda2" TYPE="crypt" FSTYPE="btrfs" MOUNTPOINTS="""#;
        let usage = super::target_usage("/dev/sda", listing).unwrap();
        assert!(usage.mounts.is_empty());
        assert_eq!(
            usage.layers,
            [super::Layer::Luks("/dev/mapper/luks-example".into())]
        );
        assert!(
            super::target_usage(
                "/dev/sda",
                &listing.replace("sda2\" TYPE=\"crypt", "sdb2\" TYPE=\"crypt")
            )
            .is_err()
        );
        assert!(
            super::target_usage("/dev/sda", &listing.replace("crypto_LUKS", "LVM2_member"))
                .is_err()
        );
    }

    #[test]
    fn stacked_volumes_release_once_in_dependency_order() {
        let listing = r#"NAME="/dev/sda" TYPE="disk"
NAME="/dev/sda1" PKNAME="/dev/sda" TYPE="part" FSTYPE="linux_raid_member"
NAME="/dev/md127" PKNAME="/dev/sda1" TYPE="raid1" FSTYPE="crypto_LUKS"
NAME="/dev/sda2" PKNAME="/dev/sda" TYPE="part" FSTYPE="linux_raid_member"
NAME="/dev/md127" PKNAME="/dev/sda2" TYPE="raid1" FSTYPE="crypto_LUKS"
NAME="/dev/mapper/vault" KNAME="/dev/dm-0" PKNAME="/dev/md127" TYPE="crypt" FSTYPE="LVM2_member"
NAME="/dev/mapper/vg-root" PKNAME="/dev/dm-0" TYPE="lvm" FSTYPE="btrfs""#;
        let mut calls = vec![];
        super::target_usage("/dev/sda", listing)
            .unwrap()
            .release(
                |cmd, args| {
                    calls.push(format!("{cmd} {}", args.join(" ")));
                    Ok(())
                },
                |_, _| panic!("no mounts"),
            )
            .unwrap();
        assert_eq!(
            calls,
            [
                "lvchange -an /dev/mapper/vg-root",
                "cryptsetup close /dev/mapper/vault",
                "mdadm --stop /dev/md127"
            ]
        );
    }

    #[test]
    fn busy_mount_stops_before_close() {
        let usage = super::TargetUsage {
            mounts: vec![(
                "/run/media/fluff/Fluff Linux".into(),
                "/dev/mapper/luks-example".into(),
            )],
            layers: vec![super::Layer::Luks("/dev/mapper/luks-example".into())],
            ..Default::default()
        };
        let error = usage
            .release(
                |_, _| panic!("must not close a busy mapping"),
                |device, path| {
                    assert_eq!(device, "/dev/mapper/luks-example");
                    assert_eq!(path, "/run/media/fluff/Fluff Linux");
                    Err("busy".into())
                },
            )
            .unwrap_err();
        assert_eq!(error, "busy");
    }

    #[test]
    fn release_only_target_mounts_and_swap() {
        let listing = r#"NAME="/dev/nvme0n1" PKNAME="" TYPE="disk" MOUNTPOINTS=""
NAME="/dev/nvme0n1p2" PKNAME="/dev/nvme0n1" TYPE="part" MOUNTPOINTS="[SWAP]"
NAME="/dev/nvme0n1p3" PKNAME="/dev/nvme0n1" TYPE="part" MOUNTPOINTS="/run/media/fluff/Fluff\x20Linux\x0a/run/media/fluff/Fluff\x20Linux/home""#;
        let usage = super::target_usage("/dev/nvme0n1", listing).unwrap();
        assert_eq!(usage.swap, ["/dev/nvme0n1p2"]);
        assert_eq!(
            usage
                .mounts
                .iter()
                .map(|(path, _)| path.as_str())
                .collect::<Vec<_>>(),
            [
                "/run/media/fluff/Fluff Linux/home",
                "/run/media/fluff/Fluff Linux"
            ]
        );
        assert!(usage.layers.is_empty());
        assert!(
            super::target_usage(
                "/dev/nvme0n1",
                &listing.replace("[SWAP]", "/run/archiso/bootmnt")
            )
            .is_err()
        );
        assert!(super::target_usage("/dev/nvme0n1", "").is_err());
    }

    #[test]
    fn lsblk_fields_match_complete_keys_and_decode_spaces() {
        let line = r#"NAME="/dev/sda" KNAME="sda" LABEL="Fluff\x20Linux""#;

        assert_eq!(field(line, "NAME"), "/dev/sda");
        assert_eq!(field(line, "LABEL"), "Fluff Linux");
        assert_eq!(field(line, "ME"), "");
        assert_eq!(decode_lsblk_value(r"USB\x20Storage"), "USB Storage");
    }

    #[test]
    fn transaction_counter_uses_the_latest_valid_counter() {
        let line = "(1304/1304) checking keys (183/1304) checking package integrity";

        assert_eq!(transaction_counter(line), Some((183, 1304)));
        assert_eq!(transaction_counter("(15/10) invalid"), None);
    }

    #[test]
    fn verification_stage_distinguishes_both_integrity_passes() {
        let first = verification_stage("(183/1304) checking package integrity").unwrap();
        let second = verification_stage("(42/1304) loading package files").unwrap();

        assert_eq!(first.4, Some((1, 2)));
        assert_eq!(second.4, Some((2, 2)));
    }

    #[test]
    fn flu_protocol_keeps_progress_and_requires_successful_final_event() {
        let mut state = UpdateProtocolState::default();
        let mut updates = Vec::new();
        handle_update_protocol_line(
            r#"{"protocol":1,"event":"progress","state":{"phase":"downloading","progress":42.6,"completed_packages":2,"total_packages":5,"speed":"10 MiB/s"},"display":{"downloadedSize":"100 MiB","totalDownloadSize":"200 MiB"}}"#,
            &mut state,
            &mut |progress| updates.push(progress),
        );
        handle_update_protocol_line(
            r#"{"protocol":1,"event":"progress","state":{"phase":"installing","progress":60,"completed_packages":3,"total_packages":5},"display":{}}"#,
            &mut state,
            &mut |progress| updates.push(progress),
        );
        handle_update_protocol_line(
            r#"{"protocol":1,"event":"finished","code":0,"state":{"phase":"complete"}}"#,
            &mut state,
            &mut |progress| updates.push(progress),
        );

        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0].completed, 43);
        assert_eq!(updates[0].status, "Downloading updates...");
        assert_eq!(updates[0].detail, "43% - 100 MiB / 200 MiB - 10 MiB/s");
        assert_eq!(updates[1].completed, 60);
        assert_eq!(updates[1].status, "Installing updates...");
        assert_eq!(updates[1].detail, "3 / 5");
        assert!(!updates[1].cancellation_allowed);
        assert_eq!(state.final_code, Some(0));
        assert!(state.protocol_error.is_none());
        assert!(state.install_started);
    }

    #[test]
    fn flu_download_failure_does_not_cross_the_install_boundary() {
        let mut state = UpdateProtocolState::default();
        let mut updates = Vec::new();
        handle_update_protocol_line(
            r#"{"protocol":1,"event":"progress","state":{"phase":"downloading","progress":68},"display":{}}"#,
            &mut state,
            &mut |progress| updates.push(progress),
        );
        handle_update_protocol_line(
            r#"{"protocol":1,"event":"progress","state":{"phase":"failed","failed_phase":"downloading","progress":68},"display":{"errorMessage":"Download failed"}}"#,
            &mut state,
            &mut |progress| updates.push(progress),
        );
        handle_update_protocol_line(
            r#"{"protocol":1,"event":"finished","code":1,"state":{"phase":"failed","failed_phase":"downloading"},"detail":"Download failed"}"#,
            &mut state,
            &mut |progress| updates.push(progress),
        );

        assert!(!state.install_started);
        assert!(!update_failure_is_fatal(&state));
        assert_eq!(state.final_code, Some(1));
        assert_eq!(state.failure_message.as_deref(), Some("Download failed"));
    }

    #[test]
    fn flu_reported_failure_phase_controls_whether_installation_stops() {
        let mut state = UpdateProtocolState {
            install_started: true,
            ..UpdateProtocolState::default()
        };
        let mut updates = Vec::new();
        handle_update_protocol_line(
            r#"{"protocol":1,"event":"finished","code":1,"state":{"phase":"failed","failed_phase":"downloading"},"detail":"No internet connection"}"#,
            &mut state,
            &mut |progress| updates.push(progress),
        );
        assert!(!update_failure_is_fatal(&state));

        handle_update_protocol_line(
            r#"{"protocol":1,"event":"finished","code":1,"state":{"phase":"failed","failed_phase":"installing"},"detail":"Package installation failed"}"#,
            &mut state,
            &mut |progress| updates.push(progress),
        );
        assert!(update_failure_is_fatal(&state));
    }

    #[test]
    fn splash_configuration_requires_complete_words() {
        assert!(configuration_assignment_contains(
            "HOOKS=(base systemd plymouth autodetect)\n",
            "HOOKS",
            "plymouth",
        ));
        assert!(configuration_assignment_contains(
            "GRUB_CMDLINE_LINUX_DEFAULT=\"loglevel=3 quiet splash\"\n",
            "GRUB_CMDLINE_LINUX_DEFAULT",
            "splash",
        ));
        assert!(!configuration_assignment_contains(
            "# HOOKS=(base systemd plymouth)\nHOOKS=(base systemd)\n",
            "HOOKS",
            "plymouth",
        ));
        assert!(!configuration_assignment_contains(
            "GRUB_CMDLINE_LINUX_DEFAULT=\"quiet splashy\"\n",
            "GRUB_CMDLINE_LINUX_DEFAULT",
            "splash",
        ));
    }

    #[test]
    fn plymouth_configuration_is_added_to_the_target_files() {
        assert_eq!(
            ensure_mkinitcpio_plymouth(
                "HOOKS=(base systemd autodetect microcode modconf kms block filesystems fsck)\n"
            )
            .unwrap(),
            "HOOKS=(base systemd plymouth autodetect microcode modconf kms block filesystems fsck)\n"
        );
        assert_eq!(
            ensure_mkinitcpio_plymouth("HOOKS=(base udev block filesystems)\n").unwrap(),
            "HOOKS=(base udev plymouth block filesystems)\n"
        );
        assert_eq!(
            ensure_grub_splash(
                "GRUB_DISTRIBUTOR=\"Fluff Linux\"\nGRUB_CMDLINE_LINUX_DEFAULT=\"quiet\"\n"
            )
            .unwrap(),
            "GRUB_DISTRIBUTOR=\"Fluff Linux\"\nGRUB_CMDLINE_LINUX_DEFAULT=\"quiet splash\"\n"
        );
    }
}
