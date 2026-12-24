//! LUKS wraps the Btrfs filesystem, including its swap subvolume. The ESP
//! remains readable by firmware and GRUB.
use super::{privileged_program, run_cleanup, wait_for_privileged_child};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

pub fn tpm_available() -> bool {
    Path::new("/dev/tpmrm0").exists()
        && Path::new("/usr/bin/systemd-cryptenroll").exists()
        && fs::read_to_string("/sys/class/tpm/tpm0/tpm_version_major")
            .is_ok_and(|v| v.trim() == "2")
}

pub fn recovery_key() -> std::io::Result<String> {
    let mut bytes = [0u8; 16];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes
        .chunks_exact(2)
        .map(|b| format!("{:02X}{:02X}", b[0], b[1]))
        .collect::<Vec<_>>()
        .join("-"))
}

fn valid_recovery_key(key: &[u8]) -> bool {
    key.len() == 39
        && key
            .split(|b| *b == b'-')
            .all(|part| part.len() == 4 && part.iter().all(u8::is_ascii_hexdigit))
}

pub fn save_recovery_key(path: &Path, key: &[u8]) -> std::io::Result<()> {
    if !path.is_absolute() || !valid_recovery_key(key) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    // Write privately alongside the destination, then replace only after a full write.
    let mut nonce = [0u8; 16];
    fs::File::open("/dev/urandom")?.read_exact(&mut nonce)?;
    let temp = path.with_file_name(format!(".fluffinstall-{:032x}", u128::from_ne_bytes(nonce)));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let result = file
        .write_all(key)
        .and_then(|_| file.sync_all())
        .and_then(|_| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

pub struct Request {
    mode: String,
    key: Vec<u8>,
}

impl Drop for Request {
    fn drop(&mut self) {
        for byte in &mut self.key {
            // Erase our owned copy even in optimized builds.
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
    }
}

// Match cryptsetup's interactive prompt even though --key-file=- accepts more.
fn valid_password(key: &[u8]) -> bool {
    (1..=512).contains(&key.len()) && key.iter().all(|b| matches!(b, b' '..=b'~'))
}

impl Request {
    pub fn new(mode: String, key: String) -> Self {
        Self {
            mode,
            key: key.into_bytes(),
        }
    }

    pub fn prepare(&self) -> Result<Option<Volume>, String> {
        let tpm = match self.mode.as_str() {
            "off" if self.key.is_empty() => return Ok(None),
            "password" if valid_password(&self.key) => false,
            "tpm" if valid_recovery_key(&self.key) => true,
            _ => return Err("Invalid drive encryption settings.".into()),
        };
        if tpm && !tpm_available() {
            return Err("TPM 2.0 is unavailable. Choose password encryption.".into());
        }
        if !Path::new("/usr/bin/cryptsetup").exists() {
            return Err("The live system is missing cryptsetup.".into());
        }
        let uuid = fs::read_to_string("/proc/sys/kernel/random/uuid")
            .map_err(|_| "Could not generate a LUKS identifier.")?
            .trim()
            .to_owned();
        Ok(Some(Volume {
            name: format!("flufflinux-{uuid}"),
            uuid,
            tpm,
            opened: false,
        }))
    }
}

// Keep the key out of arguments, environment, logs and temporary files.
fn pipe_input(program: &str, args: &[&str], input: &[u8]) -> Result<(), String> {
    let error = || format!("Drive encryption failed while running {program}.");
    let mut child = Command::new("pkexec")
        .process_group(0)
        .arg(privileged_program(program))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .map_err(|_| error())?;
    let written = child.stdin.take().unwrap().write_all(input);
    let status = wait_for_privileged_child(&mut child).map_err(|_| error())?;
    if written.is_ok() && status.success() {
        Ok(())
    } else {
        Err(error())
    }
}

pub struct Volume {
    name: String,
    uuid: String,
    tpm: bool,
    opened: bool,
}

impl Volume {
    pub fn format_and_open(
        &mut self,
        partition: &str,
        request: &Request,
    ) -> Result<String, String> {
        pipe_input(
            "cryptsetup",
            &[
                "luksFormat",
                "--type",
                "luks2",
                "--batch-mode",
                "--uuid",
                &self.uuid,
                "--key-file=-",
                partition,
            ],
            &request.key,
        )?;
        if self.tpm {
            // The original slot remains usable with the saved recovery key.
            pipe_input(
                "systemd-cryptenroll",
                &[
                    "--unlock-key-file=/dev/stdin",
                    "--tpm2-device=auto",
                    "--tpm2-pcrs=7",
                    partition,
                ],
                &request.key,
            )?;
        }
        // The random mapping name belongs only to this installation. Cleanup
        // also covers cancellation immediately after device creation.
        self.opened = true;
        pipe_input(
            "cryptsetup",
            &["open", "--key-file=-", partition, &self.name],
            &request.key,
        )?;
        Ok(format!("/dev/mapper/{}", self.name))
    }

    fn crypttab_entry(&self) -> String {
        let token = if self.tpm { ",tpm2-device=auto" } else { "" };
        format!(
            "\n{} UUID={} none luks,x-initrd.attach{token}\n",
            self.name, self.uuid
        )
    }

    pub fn configure_boot(&self) -> Result<(), String> {
        let path = "/mnt/etc/mkinitcpio.conf";
        let config =
            fs::read_to_string(path).map_err(|_| "Cannot read target boot configuration.")?;
        let updated = encrypted_hooks(&config)?;
        pipe_input("tee", &[path], updated.as_bytes())?;
        // Arch's sd-encrypt embeds x-initrd.attach entries into the initramfs.
        pipe_input(
            "tee",
            &["-a", "/mnt/etc/crypttab"],
            self.crypttab_entry().as_bytes(),
        )
    }

    pub fn close(&mut self) -> Result<(), String> {
        if self.opened {
            run_cleanup("cryptsetup", &["close", &self.name])
                .map_err(|_| "Could not close the encrypted drive.")?;
            self.opened = false;
        }
        Ok(())
    }
}

impl Drop for Volume {
    fn drop(&mut self) {
        if self.opened {
            let _ = run_cleanup("cryptsetup", &["close", "--deferred", &self.name]);
        }
    }
}

fn encrypted_hooks(config: &str) -> Result<String, String> {
    let error = "Encrypted boot requires systemd, keyboard, block and filesystems hooks.";
    let mut result = String::new();
    let mut found = false;
    for line in config.split_inclusive('\n') {
        if !line.trim_start().starts_with("HOOKS=") {
            result.push_str(line);
            continue;
        }
        let (prefix, rest) = line.split_once('(').ok_or(error)?;
        let (list, suffix) = rest.split_once(')').ok_or(error)?;
        let mut hooks: Vec<_> = list
            .split_whitespace()
            .filter(|h| *h != "sd-encrypt")
            .collect();
        let index = hooks
            .iter()
            .position(|h| *h == "filesystems")
            .ok_or(error)?;
        if !["systemd", "keyboard", "block"]
            .iter()
            .all(|h| hooks[..index].contains(h))
        {
            return Err(error.into());
        }
        hooks.insert(index, "sd-encrypt");
        result.push_str(&format!("{prefix}({}){suffix}", hooks.join(" ")));
        found = true;
    }
    if found { Ok(result) } else { Err(error.into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boot_hooks_are_ordered_and_idempotent() {
        let config =
            "# HOOKS=(udev)\nHOOKS=(base systemd plymouth keyboard block filesystems fsck)\n";
        let updated = encrypted_hooks(config).unwrap();
        assert_eq!(
            updated,
            config.replace("block filesystems", "block sd-encrypt filesystems")
        );
        assert_eq!(encrypted_hooks(&updated).unwrap(), updated);
        assert!(encrypted_hooks("HOOKS=(udev keyboard block filesystems)").is_err());
        assert!(encrypted_hooks("# HOOKS=(systemd)").is_err());
    }

    #[test]
    fn only_explicit_off_skips_encryption() {
        assert!(
            Request::new("off".into(), String::new())
                .prepare()
                .unwrap()
                .is_none()
        );
        assert!(
            Request::new("password".into(), String::new())
                .prepare()
                .is_err()
        );
        for mode in ["", "tpm", "off"] {
            assert!(Request::new(mode.into(), "short".into()).prepare().is_err());
        }
    }

    #[test]
    fn password_uses_interactive_byte_limit() {
        for value in ["x", " ", " !Ab3~ ", &"a".repeat(512)] {
            assert!(valid_password(value.as_bytes()));
        }
        for value in [
            "",
            "a\0b",
            "a\nb",
            "a\rb",
            "é",
            "שלום",
            "🔑",
            &"a".repeat(513),
        ] {
            assert!(!valid_password(value.as_bytes()));
        }
    }

    #[test]
    fn export_exact_key_privately() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("fluff-export-{}", recovery_key().unwrap()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("key with spaces");
        let key = recovery_key().unwrap();
        save_recovery_key(&path, key.as_bytes()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), key.as_bytes());
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
        assert!(save_recovery_key(&path, b"invalid").is_err());
        assert_eq!(fs::read(&path).unwrap(), key.as_bytes());
        let next = recovery_key().unwrap();
        save_recovery_key(&path, next.as_bytes()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), next.as_bytes());
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn recovery_and_boot_options() {
        let key = recovery_key().unwrap();
        assert_eq!(key.len(), 39);
        assert_eq!(key.split('-').count(), 8);
        assert_ne!(key, recovery_key().unwrap());
        let mut v = Volume {
            name: "test".into(),
            uuid: "123".into(),
            tpm: false,
            opened: false,
        };
        assert_eq!(
            v.crypttab_entry(),
            "\ntest UUID=123 none luks,x-initrd.attach\n"
        );
        v.tpm = true;
        assert!(v.crypttab_entry().ends_with(",tpm2-device=auto\n"));
    }
}
