//! The one system change flashing needs: a udev rule that gives the logged-in user access to the chip's ROM
//! loaders (0bda:5842, 0bda:5829). The running camera is a normal /dev/videoN and needs nothing.
use std::io::Write;
use std::process::{Command, Stdio};

pub const RULE_PATH: &str = "/etc/udev/rules.d/70-hbvflash.rules";

pub const RULE: &str = include_str!("../data/70-hbvflash.rules");

const SCRIPT: &str = "cat > /etc/udev/rules.d/70-hbvflash.rules && chmod 644 /etc/udev/rules.d/70-hbvflash.rules \
    && udevadm control --reload-rules \
    && udevadm trigger --subsystem-match=usb --attr-match=idVendor=0bda --attr-match=idProduct=5842 \
    && udevadm trigger --subsystem-match=usb --attr-match=idVendor=0bda --attr-match=idProduct=5829";

/// Do the installed rules grant access to every loader in usb::LOADER_IDS?
pub fn installed() -> bool {
    crate::usb::LOADER_IDS.iter().all(|&(v, p)| covered(&format!("\"{:04x}\"", v), &format!("\"{:04x}\"", p)))
}

fn covered(vid: &str, pid: &str) -> bool {
    for dir in ["/etc/udev/rules.d", "/run/udev/rules.d", "/usr/lib/udev/rules.d", "/lib/udev/rules.d"] {
        let Ok(rd) = std::fs::read_dir(dir) else { continue };
        for e in rd.flatten() {
            if !e.file_name().to_string_lossy().ends_with(".rules") {
                continue;
            }
            let text = std::fs::read_to_string(e.path()).unwrap_or_default();
            if text.lines().any(|l| {
                let l = l.trim();
                !l.starts_with('#') && l.contains(pid) && l.contains(vid) && (l.contains("uaccess") || l.contains("MODE="))
            }) {
                return true;
            }
        }
    }
    false
}

/// Write the rule and reload udev, as root directly or through pkexec (graphical password prompt).
pub fn install() -> Result<(), String> {
    let root = unsafe { libc::geteuid() } == 0;
    let mut cmd = if root {
        Command::new("sh")
    } else {
        let mut c = Command::new("pkexec");
        c.arg("sh");
        c
    };
    let mut child = cmd
        .args(["-c", SCRIPT])
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run {}: {}", if root { "sh" } else { "pkexec" }, e))?;
    child.stdin.take().unwrap().write_all(RULE.as_bytes()).map_err(|e| e.to_string())?;
    let st = child.wait().map_err(|e| e.to_string())?;
    match st.code() {
        Some(0) => Ok(()),
        Some(126) | Some(127) if !root => Err("cancelled (no admin permission given)".into()),
        _ => Err(format!("installing the rule failed ({})", st)),
    }
}
