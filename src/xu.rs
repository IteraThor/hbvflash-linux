//! The Realtek extension-unit (XU) mailbox: the command channel of the RTS58xx bridge, the same in the running
//! firmware and in the ROM loader. Only the transport differs:
//!
//!   * running camera: UVCIOC_CTRL_QUERY on /dev/videoN through uvcvideo (works while another program streams)
//!   * ROM loader: uvcvideo can't bind it (no streaming), so raw UVC class requests over usbfs
//!
//! Protocol (XU unit 4, selector 0x0A = 8-byte command / status, selector 0x0B = 8-byte data window):
//!   * command packet: [group, opcode, a0, a1, len_lo, len_hi, a2, a3], address = a0 | a1<<8 | a2<<16 | a3<<24
//!   * status packet: [state, 8, ...]; state 0 idle, 1 read data pending, 2 waiting for write data, >2 error
//!   * group 0xFF resets the mailbox to idle (also clears an error state)
use crate::usb::{Device, Usbfs};
use std::ffi::CString;
use std::io;
use std::time::Duration;

pub const UVC_SET_CUR: u8 = 0x01;
pub const UVC_GET_CUR: u8 = 0x81;
const XU_UNIT: u8 = 4;
const CS_CMD: u8 = 0x0A;
const CS_DATA: u8 = 0x0B;
const PKT: usize = 8;
const STATE_IDLE: u8 = 0;

pub const OP_MEM_READ: (u8, u8) = (0x00, 0xC2);
pub const OP_MEM_WRITE: (u8, u8) = (0x00, 0x82);

pub trait Transport {
    /// One UVC request on the XU: `data` is the payload (SET) or is filled (GET).
    fn query(&self, selector: u8, request: u8, data: &mut [u8]) -> io::Result<()>;
}

// --- running camera: uvcvideo ioctl ------------------------------------------------------------------------

#[repr(C)]
struct XuQuery {
    unit: u8,
    selector: u8,
    query: u8,
    size: u16,
    data: *mut u8,
}

const UVCIOC_CTRL_QUERY: u32 = (3 << 30) | ((std::mem::size_of::<XuQuery>() as u32) << 16) | ((b'u' as u32) << 8) | 0x21;

/// /dev/videoN of a running camera. Holds the per-camera mailbox lock that other hbvcal / SUIT tools use too,
/// so nobody else sends XU commands meanwhile.
pub struct UvcNode {
    fd: i32,
    lock_fd: i32,
}

impl UvcNode {
    pub fn open(video: &str) -> io::Result<UvcNode> {
        let c = CString::new(video).unwrap();
        let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let run = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
        let key = std::fs::canonicalize(video)
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .unwrap_or_else(|| "video".into());
        let lp = CString::new(format!("{}/hbvcal-xu-{}.lock", run, key)).unwrap();
        let lock_fd = unsafe { libc::open(lp.as_ptr(), libc::O_RDWR | libc::O_CREAT | libc::O_CLOEXEC, 0o600) };
        if lock_fd >= 0 {
            unsafe { libc::flock(lock_fd, libc::LOCK_EX) };
        }
        Ok(UvcNode { fd, lock_fd })
    }
}

impl Transport for UvcNode {
    fn query(&self, selector: u8, request: u8, data: &mut [u8]) -> io::Result<()> {
        let mut q = XuQuery { unit: XU_UNIT, selector, query: request, size: data.len() as u16, data: data.as_mut_ptr() };
        if unsafe { libc::ioctl(self.fd, UVCIOC_CTRL_QUERY as _, &mut q) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for UvcNode {
    fn drop(&mut self) {
        unsafe {
            if self.lock_fd >= 0 {
                libc::close(self.lock_fd);
            }
            libc::close(self.fd);
        }
    }
}

// --- ROM loader: usbfs -------------------------------------------------------------------------------------

pub struct LoaderUsb(Usbfs);

impl LoaderUsb {
    pub fn open(dev: &Device) -> io::Result<LoaderUsb> {
        Ok(LoaderUsb(Usbfs::open(dev, 0)?))
    }
}

impl Transport for LoaderUsb {
    fn query(&self, selector: u8, request: u8, data: &mut [u8]) -> io::Result<()> {
        let rt = if request & 0x80 != 0 { 0xA1 } else { 0x21 };
        let index = ((XU_UNIT as u16) << 8) | 0; // unit << 8 | VideoControl interface 0
        self.0.control(rt, request, (selector as u16) << 8, index, data, 10_000).map(|_| ())
    }
}

// --- mailbox -----------------------------------------------------------------------------------------------

pub struct Mailbox<T: Transport> {
    t: T,
    delay: Duration,
}

fn err(msg: String) -> io::Error {
    io::Error::other(msg)
}

impl<T: Transport> Mailbox<T> {
    pub fn new(t: T) -> Self {
        Mailbox { t, delay: Duration::from_millis(2) }
    }

    pub fn state(&self) -> io::Result<u8> {
        let mut s = [0u8; PKT];
        self.t.query(CS_CMD, UVC_GET_CUR, &mut s)?;
        Ok(s[0])
    }

    pub fn reset(&self) -> io::Result<()> {
        let mut p = [0u8; PKT];
        p[0] = 0xFF;
        self.t.query(CS_CMD, UVC_SET_CUR, &mut p)
    }

    /// Send one command; resets a stuck mailbox first.
    pub fn command(&self, group: u8, opcode: u8, addr: u32, length: u16) -> io::Result<()> {
        if self.state()? != STATE_IDLE {
            self.reset()?;
        }
        let mut p = [0u8; PKT];
        p[0] = group;
        p[1] = opcode;
        p[2..4].copy_from_slice(&((addr & 0xFFFF) as u16).to_le_bytes());
        p[4..6].copy_from_slice(&length.to_le_bytes());
        p[6..8].copy_from_slice(&((addr >> 16) as u16).to_le_bytes());
        if let Err(e) = self.t.query(CS_CMD, UVC_SET_CUR, &mut p) {
            let code = self.state().unwrap_or(255);
            let _ = self.reset();
            return Err(err(format!("command {:02X}:{:02X} rejected ({}), firmware state {}", group, opcode, e, code)));
        }
        std::thread::sleep(self.delay);
        Ok(())
    }

    pub fn read(&self, op: (u8, u8), addr: u32, length: usize) -> io::Result<Vec<u8>> {
        self.command(op.0, op.1, addr, length as u16)?;
        let mut out = Vec::with_capacity(length);
        while out.len() < length {
            let mut chunk = [0u8; PKT];
            if self.t.query(CS_DATA, UVC_GET_CUR, &mut chunk).is_err() {
                let code = self.state().unwrap_or(255);
                let _ = self.reset();
                return Err(err(format!("read {:02X}:{:02X} @0x{:X} failed, firmware state {}", op.0, op.1, addr, code)));
            }
            let take = (length - out.len()).min(PKT);
            out.extend_from_slice(&chunk[..take]);
        }
        Ok(out)
    }

    pub fn write(&self, op: (u8, u8), payload: &[u8], addr: u32) -> io::Result<()> {
        self.command(op.0, op.1, addr, payload.len() as u16)?;
        for chunk in payload.chunks(PKT) {
            let mut p = [0u8; PKT];
            p[..chunk.len()].copy_from_slice(chunk);
            if self.t.query(CS_DATA, UVC_SET_CUR, &mut p).is_err() {
                let code = self.state().unwrap_or(255);
                let _ = self.reset();
                return Err(err(format!("write {:02X}:{:02X} @0x{:X} failed, firmware state {}", op.0, op.1, addr, code)));
            }
        }
        let st = self.state()?;
        if st != STATE_IDLE {
            let _ = self.reset();
            return Err(err(format!("write {:02X}:{:02X} @0x{:X} ended in firmware state {}", op.0, op.1, addr, st)));
        }
        Ok(())
    }

    pub fn mem_read(&self, addr: u32, length: usize) -> io::Result<Vec<u8>> {
        self.read(OP_MEM_READ, addr, length)
    }

    pub fn mem_write(&self, addr: u32, data: &[u8]) -> io::Result<()> {
        self.write(OP_MEM_WRITE, data, addr)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg(target_pointer_width = "64")]
    fn ioctl_number() {
        assert_eq!(super::UVCIOC_CTRL_QUERY, 0xC0107521);
    }
}
