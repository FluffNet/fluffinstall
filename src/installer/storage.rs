//! Check the complete backing set before releasing a layer. lsblk filtered by
//! disk can omit the other parents of a shared mapping.
use super::{command_output, field};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

#[derive(Debug, PartialEq)]
pub(super) enum Layer {
    Luks(String),
    LogicalVolume(String),
    Raid(String),
}

impl Layer {
    pub(super) fn release(
        &self,
        execute: &mut impl FnMut(&str, &[&str]) -> Result<(), String>,
    ) -> Result<(), String> {
        match self {
            Self::Luks(name) => execute("cryptsetup", &["close", name]).map_err(|_| {
                format!("Could not lock {name}. Close apps using this drive and try again.")
            }),
            Self::LogicalVolume(name) => execute("lvchange", &["-an", name])
                .map_err(|_| format!("Could not deactivate logical volume {name}.")),
            Self::Raid(name) => execute("mdadm", &["--stop", name])
                .map_err(|_| format!("Could not stop RAID array {name}.")),
        }
    }
}

fn verify_groups(report: &str, selected: &HashSet<String>) -> Result<(), String> {
    let error = "Could not verify the selected drive's LVM volume groups.";
    let json: serde_json::Value = serde_json::from_str(report).map_err(|_| error)?;
    let rows = json["report"][0]["pv"].as_array().ok_or(error)?;
    let mut seen = HashSet::new();
    let mut counts = HashMap::new();
    for row in rows {
        let name = row["pv_name"].as_str().ok_or(error)?;
        if !selected.contains(name) || !seen.insert(name) {
            continue;
        }
        let group = row["vg_uuid"].as_str().ok_or(error)?;
        if group.is_empty() {
            continue;
        }
        let total = row["pv_count"]
            .as_str()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .ok_or(error)?;
        let entry = counts.entry(group).or_insert((total, 0usize));
        entry.1 += 1;
    }
    if seen.len() != selected.len() {
        return Err(error.into());
    }
    if counts.values().any(|(total, local)| total != local) {
        return Err("An LVM volume group includes another or missing drive.".into());
    }
    Ok(())
}

pub(super) fn verify(listing: &str) -> Result<(), String> {
    let mut physical = HashSet::new();
    let mut kernels = HashSet::new();
    let error = "Could not verify the devices backing the selected drive.";
    for line in listing.lines() {
        let kernel = field(line, "KNAME");
        kernels.insert(kernel.strip_prefix("/dev/").ok_or(error)?.to_owned());
        if field(line, "FSTYPE") == "LVM2_member" {
            physical.insert(field(line, "NAME"));
        }
    }
    for kernel in &kernels {
        let base = Path::new("/sys/class/block").join(kernel);
        if base.join("partition").exists() {
            continue;
        }
        let mut members = 0;
        for slave in fs::read_dir(base.join("slaves")).map_err(|_| error)? {
            let name = slave.map_err(|_| error)?.file_name();
            if !kernels.contains(name.to_str().ok_or(error)?) {
                return Err(format!("/dev/{kernel} also uses another drive."));
            }
            members += 1;
        }
        if members == 0 && (kernel.starts_with("dm-") || base.join("md").is_dir()) {
            return Err(error.into());
        }
        if base.join("md").is_dir() {
            let expected = fs::read_to_string(base.join("md/raid_disks")).map_err(|_| error)?;
            let degraded = base.join("md/degraded");
            if expected.trim().parse::<usize>().map_err(|_| error)? > members
                || (degraded.exists()
                    && fs::read_to_string(degraded).map_err(|_| error)?.trim() != "0")
            {
                return Err(format!("RAID array /dev/{kernel} has missing members."));
            }
        }
    }
    if !physical.is_empty() {
        let output = command_output(
            "pkexec",
            &[
                "/usr/bin/pvs",
                "--readonly",
                "--reportformat",
                "json",
                "-o",
                "pv_name,vg_uuid,pv_count",
            ],
        )
        .ok()
        .filter(|o| o.status.success())
        .ok_or(error)?;
        verify_groups(
            std::str::from_utf8(&output.stdout).map_err(|_| error)?,
            &physical,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_or_missing_volume_group_members_block_release() {
        let report = r#"{"report":[{"pv":[{"pv_name":"/dev/a1","vg_uuid":"vg","pv_count":"2"},{"pv_name":"/dev/b1","vg_uuid":"vg","pv_count":"2"}]}]}"#;
        let mut selected = HashSet::from(["/dev/a1".to_owned()]);
        assert!(verify_groups(report, &selected).is_err());
        selected.insert("/dev/b1".into());
        assert!(verify_groups(report, &selected).is_ok());
        assert!(verify_groups("{}", &selected).is_err());
    }
}
