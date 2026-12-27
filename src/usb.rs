//! Finding the cameras (sysfs) and talking to a USB device directly over usbfs (control transfers on EP0).
//!
//! A camera keeps its sysfs name (e.g. "1-2" or "3-1.4", bus + port chain) when it re-enumerates as the ROM
//! loader, so that name is how a camera is addressed everywhere in this program.
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const SYSFS: &str = "/sys/bus/usb/devices";

/// Mask-ROM loaders ("Generic" / "USB Boot"): RTS5842 (1V3 OV2710 boards) and RTS5829 (1V4 boards).
pub const LOADER_IDS: &[(u16, u16)] = &[(0x0BDA, 0x5842), (0x0BDA, 0x5829)];

/// GUID of the Realtek extension unit {1229a78c-47b4-4094-b0ce-db07386fb938}, as it appears in the descriptors.
const REALTEK_XU_GUID: [u8; 16] =
    [0x8c, 0xa7, 0x29, 0x12, 0xb4, 0x47, 0x94, 0x40, 0xb0, 0xce, 0xdb, 0x07, 0x38, 0x6f, 0xb9, 0x38];

/// Cameras on which entering the loader from the running firmware is verified.
const VERIFIED: &[(u16, u16)] = &[(0x0BDC, 0x2710), (0x0BDC, 0x0010)];

#[derive(Clone, Debug, PartialEq)]
pub enum Mode {
    /// running its firmware (a UVC camera with the Realtek extension unit)
    Camera,
    /// in the RTS5842 ROM loader: ready to be flashed (or left there by an interrupted flash)
    Loader,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub port: String,
    pub busnum: u32,
    pub devnum: u32,
    pub vid: u16,
    pub pid: u16,
    pub bcd: u16,
    pub manufacturer: String,
    pub product: String,
    pub serial: String,
    pub mode: Mode,
    /// /dev/videoN capture node (camera mode)
    pub video: Option<String>,
}

impl Device {
    pub fn usb_id(&self) -> String {
        format!("{:04x}:{:04x}", self.vid, self.pid)
    }

    /// Entering the loader from this camera's firmware has been tried and works.
    pub fn verified(&self) -> bool {
        VERIFIED.contains(&(self.vid, self.pid))
    }

    pub fn devnode(&self) -> String {
        format!("/dev/bus/usb/{:03}/{:03}", self.busnum, self.devnum)
    }

    pub fn name(&self) -> String {
        match self.mode {
            Mode::Loader => "Camera in update mode".into(),
            Mode::Camera if self.product.is_empty() => format!("USB camera {}", self.usb_id()),
            Mode::Camera => self.product.clone(),
        }
    }

    pub fn describe(&self) -> String {
        match self.mode {
            Mode::Loader => format!("USB port {} · ROM loader {} · ready to flash", self.port, self.usb_id()),
            Mode::Camera => {
                let mut s = format!("USB port {} · {} · version {:x}.{:02x}", self.port, self.usb_id(), self.bcd >> 8, self.bcd & 0xFF);
                if !self.serial.is_empty() {
                    s += &format!(" · serial {}", self.serial);
                }
                s
            }
        }
    }
}

fn attr(dir: &Path, name: &str) -> String {
    fs::read_to_string(dir.join(name)).map(|s| s.trim().to_string()).unwrap_or_default()
}

fn hex(dir: &Path, name: &str) -> u16 {
    u16::from_str_radix(&attr(dir, name), 16).unwrap_or(0)
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// The capture node (/dev/videoN with index 0) of a USB device.
fn video_node(dir: &Path, port: &str) -> Option<String> {
    let mut nodes = vec![];
    for intf in fs::read_dir(dir).ok()?.flatten() {
        let name = intf.file_name().to_string_lossy().to_string();
        if !name.starts_with(&format!("{}:", port)) {
            continue;
        }
        if let Ok(v) = fs::read_dir(intf.path().join("video4linux")) {
            for n in v.flatten() {
                let index = attr(&n.path(), "index");
                nodes.push((index != "0", n.file_name().to_string_lossy().to_string()));
            }
        }
    }
    nodes.sort();
    nodes.first().map(|(_, n)| format!("/dev/{}", n))
}

fn read_device(dir: &Path) -> Option<Device> {
    let port = dir.file_name()?.to_string_lossy().to_string();
    if port.contains(':') || port.starts_with("usb") {
        return None;
    }
    let (vid, pid) = (hex(dir, "idVendor"), hex(dir, "idProduct"));
    let desc = fs::read(dir.join("descriptors")).unwrap_or_default();
    if !contains(&desc, &REALTEK_XU_GUID) {
        return None;
    }
    let mode = if LOADER_IDS.contains(&(vid, pid)) { Mode::Loader } else { Mode::Camera };
    Some(Device {
        video: if mode == Mode::Camera { video_node(dir, &port) } else { None },
        busnum: attr(dir, "busnum").parse().unwrap_or(0),
        devnum: attr(dir, "devnum").parse().unwrap_or(0),
        vid,
        pid,
        bcd: hex(dir, "bcdDevice"),
        manufacturer: attr(dir, "manufacturer"),
        product: attr(dir, "product"),
        serial: attr(dir, "serial"),
        mode,
        port,
    })
}

/// Every HBV / Realtek camera on the system (running or in the loader), sorted by port.
pub fn scan() -> Vec<Device> {
    let mut out: Vec<Device> = fs::read_dir(SYSFS)
        .map(|rd| rd.flatten().filter_map(|e| read_device(&e.path())).collect())
        .unwrap_or_default();
    out.sort_by(|a, b| a.port.cmp(&b.port));
    out
}

pub fn find(port: &str) -> Option<Device> {
    read_device(&PathBuf::from(SYSFS).join(port))
}

// --- usbfs -------------------------------------------------------------------------------------------------

const fn ioc(dir: u32, ty: u8, nr: u8, size: usize) -> u32 {
    (dir << 30) | ((size as u32) << 16) | ((ty as u32) << 8) | nr as u32
}

#[repr(C)]
struct CtrlTransfer {
    request_type: u8,
    request: u8,
    value: u16,
    index: u16,
    length: u16,
    timeout: u32,
    data: *mut libc::c_void,
}

const USBDEVFS_CONTROL: u32 = ioc(3, b'U', 0, std::mem::size_of::<CtrlTransfer>());
const USBDEVFS_CLAIMINTERFACE: u32 = ioc(2, b'U', 15, 4);
const USBDEVFS_RELEASEINTERFACE: u32 = ioc(2, b'U', 16, 4);

/// An open /dev/bus/usb/BBB/DDD node with one claimed interface.
pub struct Usbfs {
    fd: i32,
    interface: Option<u32>,
}

impl Usbfs {
    pub fn open(dev: &Device, interface: u32) -> io::Result<Usbfs> {
        let path = std::ffi::CString::new(dev.devnode()).unwrap();
        let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
        if fd < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::PermissionDenied {
                return Err(io::Error::new(
                    e.kind(),
                    format!("no permission for {} – install the USB rule first (hbvflash install-rule)", dev.devnode()),
                ));
            }
            return Err(e);
        }
        let mut u = Usbfs { fd, interface: None };
        let mut n = interface;
        // no driver can bind the loader, so the claim normally succeeds; without it usbfs claims implicitly
        if unsafe { libc::ioctl(fd, USBDEVFS_CLAIMINTERFACE as _, &mut n) } == 0 {
            u.interface = Some(interface);
        }
        Ok(u)
    }

    /// One control transfer; returns the number of bytes transferred.
    pub fn control(&self, request_type: u8, request: u8, value: u16, index: u16, data: &mut [u8], timeout_ms: u32) -> io::Result<usize> {
        let mut t = CtrlTransfer {
            request_type,
            request,
            value,
            index,
            length: data.len() as u16,
            timeout: timeout_ms,
            data: data.as_mut_ptr() as *mut libc::c_void,
        };
        let r = unsafe { libc::ioctl(self.fd, USBDEVFS_CONTROL as _, &mut t) };
        if r < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(r as usize)
    }
}

impl Drop for Usbfs {
    fn drop(&mut self) {
        unsafe {
            if let Some(mut n) = self.interface {
                libc::ioctl(self.fd, USBDEVFS_RELEASEINTERFACE as _, &mut n);
            }
            libc::close(self.fd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn ioctl_numbers() {
        assert_eq!(USBDEVFS_CONTROL, 0xC0185500);
        assert_eq!(USBDEVFS_CLAIMINTERFACE, 0x8004550F);
    }
}
