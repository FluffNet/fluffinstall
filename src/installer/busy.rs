//! Release only desktop applications still holding a confirmed target mount.
use super::{INSTALLATION_CANCEL_REQUESTED, check_cancelled, command_output, run};
use std::{fs, path::Path, process, thread, time::Duration};

fn mount_id(args: &[&str]) -> Option<u64> {
    let mut options = vec!["-n", "-o", "ID"];
    options.extend_from_slice(args);
    let output = command_output("findmnt", &options).ok()?;
    if !output.status.success() {
        return None;
    }
    std::str::from_utf8(&output.stdout)
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn swap_files(swaps: &str) -> impl Iterator<Item = String> + '_ {
    swaps.lines().skip(1).filter_map(|line| {
        let mut columns = line.split_whitespace();
        let path = columns.next()?;
        (columns.next()? == "file" && path.starts_with('/')).then(|| {
            path.replace("\\040", " ")
                .replace("\\011", "\t")
                .replace("\\012", "\n")
                .replace("\\134", "\\")
        })
    })
}

fn desktop_app(group: &str) -> bool {
    group.starts_with("0::/user.slice/") && group.contains("/app.slice/app-")
}

// Include the start time so a reused PID doesn't inherit an earlier signal.
fn holder(pid: u32) -> Option<(u32, u64)> {
    if pid <= 1 || pid == process::id() {
        return None;
    }
    let group = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    if !desktop_app(&group) {
        return None;
    }
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let start = stat
        .rsplit_once(") ")?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()?;
    Some((pid, start))
}

fn holders(path: &str) -> Vec<(u32, u64)> {
    // No pkexec here. Discovery and signals run as the live desktop user.
    // fuser -M rejects paths with spaces. unmount() verifies the mount ID
    // and backing device before signaling each process instead.
    let Ok(output) = command_output("fuser", &["-m", path]) else {
        return vec![];
    };
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .filter_map(|pid| holder(pid.parse().ok()?))
        .collect()
}

pub(super) fn unmount(device: &str, path: &str) -> Result<(), String> {
    // An unrelated filesystem may have been mounted over the selected one.
    let current = || {
        let id = mount_id(&["-M", path, "-S", device])?;
        (mount_id(&["-T", path]) == Some(id)).then_some(id)
    };
    let changed = "The selected drive's mounts changed. Check the drive and try again.";
    let id = current().ok_or(changed)?;
    let swaps =
        fs::read_to_string("/proc/swaps").map_err(|_| "Cannot inspect active swap files.")?;
    for file in swap_files(&swaps) {
        if Path::new(&file).starts_with(path) && mount_id(&["-T", &file]) == Some(id) {
            check_cancelled(&INSTALLATION_CANCEL_REQUESTED)?;
            run("swapoff", &["--", &file])
                .map_err(|_| format!("Could not disable swap on {file}."))?;
        }
    }
    let attempt = || {
        check_cancelled(&INSTALLATION_CANCEL_REQUESTED)?;
        if current() != Some(id) {
            return Err(changed.to_owned());
        }
        let result = run("umount", &["--", path]);
        check_cancelled(&INSTALLATION_CANCEL_REQUESTED)?;
        Ok(result.is_ok())
    };
    if attempt()? {
        return Ok(());
    }
    let original = holders(path);
    for (signal, delay) in [("-TERM", 1500), ("-KILL", 400)] {
        let mut sent = false;
        for proc in holders(path) {
            if !original.contains(&proc) {
                continue;
            }
            check_cancelled(&INSTALLATION_CANCEL_REQUESTED)?;
            if current() != Some(id) {
                return Err(changed.into());
            }
            if holder(proc.0) == Some(proc) {
                let _ = command_output("kill", &[signal, &proc.0.to_string()]);
                sent = true;
            }
        }
        if sent {
            thread::sleep(Duration::from_millis(delay));
        }
        if attempt()? {
            return Ok(());
        }
    }
    Err(format!(
        "{path} is still in use. Close anything using this drive and try again."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_user_application_groups_are_eligible() {
        assert!(desktop_app(
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-org.kde.konsole-6015.scope/main.scope"
        ));
        assert!(!desktop_app(
            "0::/user.slice/user-1000.slice/user@1000.service/session.slice/plasma-kwin_wayland.service"
        ));
        assert!(!desktop_app("0::/system.slice/udisks2.service"));
        assert!(holder(process::id()).is_none());
    }

    #[test]
    fn swap_files_preserve_spaces_and_exclude_partitions() {
        let swaps = "Filename Type Size Used Priority\n/dev/sda1 partition 1 0 -2\n/run/media/Fluff\\040Linux/swap file 2 0 -3\n";
        assert_eq!(
            swap_files(swaps).collect::<Vec<_>>(),
            ["/run/media/Fluff Linux/swap"]
        );
    }
}
