//! Flashing an RTS5842 camera through its mask-ROM loader – the Linux equivalent of the vendor's
//! UvcCamDownload.exe (FF_UpdateEx_Standard). See docs/PROTOCOL.md for how this was worked out.
//!
//!   1. running camera -> loader: ResetToUpdateFW (00 07, mode 1); the firmware leaves a RAM magic and resets,
//!      the chip comes back as 0bda:5842 "USB Boot" on the same port
//!   2. loader: read chip revision, SPI flash ID, status register; back up the whole flash
//!   3. unprotect: drive the flash WP#/HOLD# GPIOs high, clear the SR block protection
//!   4. chip erase (this removes the boot tag first of all), write the image with the tag bytes held back,
//!      verify, write the tag LAST, verify again
//!   5. reprotect (factory SR, GPIOs restored) and reset the chip -> it boots the new firmware
//!
//! Boot rule of the ROM: it boots the flash iff flash[0x0FFE..0x1000] == 55 AA; there is no checksum. Because the
//! tag is written only after the full image verified, any interruption leaves the camera in the loader, where
//! it can simply be flashed again.
use crate::usb::{self, Device, Mode};
use crate::xu::{LoaderUsb, Mailbox, UvcNode};
use sha2::{Digest, Sha256};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error(e.to_string())
    }
}

impl From<String> for Error {
    fn from(s: String) -> Self {
        Error(s)
    }
}

impl From<&str> for Error {
    fn from(s: &str) -> Self {
        Error(s.into())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

macro_rules! bail {
    ($($t:tt)*) => { return Err(Error(format!($($t)*))) };
}

const SPI: u8 = 0x02;
const SPI_ERASE_CHIP: u8 = 0x04;
const SPI_WRITE: u8 = 0x82;
const SPI_WRITE_SR: u8 = 0x83;
const SPI_READ: u8 = 0xC2;
const SPI_READ_ID: u8 = 0xC1;
const SPI_READ_SR: u8 = 0xC3;
const SPI_WRITE_TAG: u8 = 0x13;
const OP_RESET_TO_UPDATE: (u8, u8) = (0x00, 0x07);
const OP_CHIP_RESET: (u8, u8) = (0x00, 0x09);
const STATE_ERROR: u8 = 9;

const TAG_ADDR: usize = 0x0FFE;
const TAG: [u8; 2] = [0x55, 0xAA];
const CHUNK: usize = 0x1000;
const PAGE: usize = 0x100;
const IMAGE_MIN: usize = 0x20000;
const RTS5842_HEADER: [u8; 6] = [0x12, 0x34, 0x56, 0x78, 0x58, 0x42];

pub struct FlashChip {
    pub id: [u8; 3],
    pub name: &'static str,
    pub size: usize,
    /// status register the vendor tool restores after flashing (block protection on)
    pub sr_factory: u8,
}

pub const FLASH_CHIPS: &[FlashChip] = &[FlashChip { id: [0x30, 0x85, 0x12], name: "Puya 2 Mbit", size: 0x40000, sr_factory: 0x8C }];

// The flash WP#/HOLD# lines hang on GPIOs (XDATA FEA0/FEA1 output enable, FEA6/FEA7 level). Write-status only
// works while they are driven high. Sequence and bits as the vendor tool does it for chip revision 0x6010/0x9010.
const GPIO_ORDER: [u32; 4] = [0xFEA0, 0xFEA6, 0xFEA1, 0xFEA7];
const GPIO_UNLOCK_OR: [u8; 4] = [0x01, 0x01, 0x0C, 0x0C];
pub const SUPPORTED_REVS: [u16; 2] = [0x6010, 0x9010];

// --- progress reporting --------------------------------------------------------------------------------------

pub enum Ev {
    Log(String),
    Stage(String),
    /// 0..1 for the current camera
    Progress(f64),
}

pub struct Report<'a> {
    f: &'a mut dyn FnMut(Ev),
    lo: f64,
    hi: f64,
}

impl<'a> Report<'a> {
    pub fn new(f: &'a mut dyn FnMut(Ev)) -> Self {
        Report { f, lo: 0.0, hi: 1.0 }
    }
    pub fn log(&mut self, s: impl Into<String>) {
        (self.f)(Ev::Log(s.into()))
    }
    fn stage(&mut self, name: &str, lo: f64, hi: f64) {
        self.lo = lo;
        self.hi = hi;
        (self.f)(Ev::Stage(name.into()));
        (self.f)(Ev::Progress(lo));
    }
    fn frac(&mut self, x: f64) {
        (self.f)(Ev::Progress(self.lo + (self.hi - self.lo) * x.clamp(0.0, 1.0)))
    }
}

// --- firmware images -----------------------------------------------------------------------------------------

#[derive(Clone)]
pub struct Image {
    /// what gets written (a 256 KiB file whose upper half is blank is cut to 128 KiB)
    pub data: Vec<u8>,
    pub build: Option<String>,
    pub usb_id: Option<(u16, u16)>,
    /// of the file as given, so it matches `sha256sum`
    pub sha256: String,
}

fn build_of(data: &[u8]) -> Option<String> {
    let r = data.windows(8).position(|w| w == b"REALSIL\0")?;
    let s = data.get(r + 8..r + 16)?;
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    Some(String::from_utf8_lossy(&s[..end]).to_string())
}

/// USB vendor/product the firmware will enumerate with (descriptor block 0xA000-0xAFFF, vendor 0bdc only).
fn usb_id_of(data: &[u8]) -> Option<(u16, u16)> {
    let block = data.get(0xA000..0xB000)?;
    let i = block.windows(2).position(|w| w == [0xDC, 0x0B])?;
    let pid = block.get(i + 2..i + 4)?;
    Some((0x0BDC, u16::from_le_bytes([pid[0], pid[1]])))
}

impl Image {
    pub fn load(path: &Path) -> Result<Image> {
        let data = std::fs::read(path).map_err(|e| Error(format!("{}: {}", path.display(), e)))?;
        Image::parse(data)
    }

    /// Refuse anything that doesn't look like an RTS5842 flash image.
    pub fn parse(mut data: Vec<u8>) -> Result<Image> {
        let sha256 = hex(&Sha256::digest(&data));
        let mut problems = vec![];
        if data.len() != 0x20000 && data.len() != 0x40000 {
            problems.push(format!("size is {} bytes, expected 131072 or 262144", data.len()));
        } else {
            if data[TAG_ADDR..TAG_ADDR + 2] != TAG {
                problems.push("no 55 AA boot tag at 0x0FFE".to_string());
            }
            if data[0x1002..0x1008] != RTS5842_HEADER {
                problems.push("no RTS5842 header at 0x1002".to_string());
            }
            if data[0] != 0x02 {
                problems.push("no 8051 reset vector at 0x0000".to_string());
            }
        }
        if !problems.is_empty() {
            bail!("not an RTS5842 camera firmware: {}", problems.join("; "));
        }
        if data.len() > IMAGE_MIN && data[IMAGE_MIN..].iter().all(|&b| b == 0xFF) {
            data.truncate(IMAGE_MIN);
        }
        Ok(Image { build: build_of(&data), usb_id: usb_id_of(&data), data, sha256 })
    }

    pub fn summary(&self) -> String {
        let mut s = vec![];
        if let Some(b) = &self.build {
            s.push(format!("build {}", b));
        }
        if let Some((v, p)) = self.usb_id {
            s.push(format!("USB ID {:04x}:{:04x}", v, p));
        }
        s.push(format!("{} KiB", self.data.len() / 1024));
        s.push(format!("sha256 {}…", &self.sha256[..12]));
        s.join(" · ")
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{:02x}", x)).collect()
}

// --- loader access -------------------------------------------------------------------------------------------

type Loader = Mailbox<LoaderUsb>;

pub struct LoaderInfo {
    pub rev: u16,
    pub spi_id: [u8; 3],
    pub sr: u8,
    pub tagged: bool,
    pub chip: Option<&'static FlashChip>,
}

impl fmt::Display for LoaderInfo {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "chip revision 0x{:04X}, flash {} ({}), status 0x{:02X}, boot tag {}",
            self.rev,
            self.chip.map(|c| c.name).unwrap_or("unknown"),
            hex(&self.spi_id),
            self.sr,
            if self.tagged { "present" } else { "missing" }
        )
    }
}

fn open_loader(port: &str) -> Result<Loader> {
    match usb::find(port) {
        Some(d) if d.mode == Mode::Loader => Ok(Mailbox::new(LoaderUsb::open(&d)?)),
        Some(_) => bail!("port {}: camera is not in update mode", port),
        None => bail!("port {}: no camera found", port),
    }
}

fn read_sr(x: &Loader) -> Result<u8> {
    Ok(x.read((SPI, SPI_READ_SR), 0, 1)?[0])
}

fn wait_ready(x: &Loader, what: &str, timeout: Duration) -> Result<u8> {
    let t0 = Instant::now();
    loop {
        let sr = read_sr(x)?;
        if sr & 0x01 == 0 {
            return Ok(sr);
        }
        if t0.elapsed() > timeout {
            bail!("flash still busy {} s after {}", timeout.as_secs(), what);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Wait until the mailbox is idle again after a long command.
fn wait_idle(x: &Loader, what: &str, timeout: Duration, mut tick: impl FnMut(f64)) -> Result<()> {
    let t0 = Instant::now();
    loop {
        let st = x.state()?;
        if st == 0 {
            return Ok(());
        }
        if st == STATE_ERROR || t0.elapsed() > timeout {
            bail!("{} failed (mailbox state {})", what, st);
        }
        tick(t0.elapsed().as_secs_f64());
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn chip_rev(x: &Loader) -> Result<u16> {
    let fe = x.mem_read(0xFE21, 2)?;
    Ok((((fe[1] & 0xF0) as u16) << 8) | (fe[0] & 0xF0) as u16)
}

fn write_sr(x: &Loader, value: u8) -> Result<u8> {
    x.write((SPI, SPI_WRITE_SR), &[value], 0)?;
    wait_ready(x, "write status", Duration::from_secs(1))
}

fn info(x: &Loader) -> Result<LoaderInfo> {
    let id = x.read((SPI, SPI_READ_ID), 0, 8)?;
    let spi_id = [id[0], id[1], id[2]];
    Ok(LoaderInfo {
        rev: chip_rev(x)?,
        spi_id,
        sr: read_sr(x)?,
        tagged: x.read((SPI, SPI_READ), TAG_ADDR as u32, 2)? == TAG,
        chip: FLASH_CHIPS.iter().find(|c| c.id == spi_id),
    })
}

fn read_range(x: &Loader, start: usize, len: usize, rep: &mut Report) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(len);
    for a in (start..start + len).step_by(CHUNK) {
        out.extend(x.read((SPI, SPI_READ), a as u32, CHUNK.min(start + len - a))?);
        rep.frac((a + CHUNK - start) as f64 / len as f64);
    }
    Ok(out)
}

struct Unprotected {
    gpio: [u8; 4],
    sr_factory: u8,
}

/// Drive WP#/HOLD# high and clear the block protection.
fn unprotect(x: &Loader, chip: &FlashChip, rep: &mut Report) -> Result<Unprotected> {
    let mut gpio = [0u8; 4];
    for (i, a) in GPIO_ORDER.iter().enumerate() {
        gpio[i] = x.mem_read(*a, 1)?[0];
    }
    for (i, a) in GPIO_ORDER.iter().enumerate() {
        x.mem_write(*a, &[gpio[i] | GPIO_UNLOCK_OR[i]])?;
    }
    let saved = Unprotected { gpio, sr_factory: chip.sr_factory };
    let sr = write_sr(x, 0x00)?;
    rep.log(format!("write protection off (status 0x{:02X})", sr));
    if sr & 0x9C != 0 {
        reprotect(x, &saved, rep)?;
        bail!("flash status still 0x{:02X} after unprotect; nothing was erased", sr);
    }
    Ok(saved)
}

/// Restore the factory status register (while WP# is still high), then the original GPIO state.
fn reprotect(x: &Loader, saved: &Unprotected, rep: &mut Report) -> Result<()> {
    let sr = write_sr(x, saved.sr_factory)?;
    for (i, a) in GPIO_ORDER.iter().enumerate() {
        x.mem_write(*a, &[saved.gpio[i]])?;
    }
    rep.log(format!("write protection on (status 0x{:02X})", sr));
    if sr != saved.sr_factory {
        bail!("flash status is 0x{:02X} after reprotect, expected 0x{:02X}", sr, saved.sr_factory);
    }
    Ok(())
}

fn first_diff(a: &[u8], b: &[u8]) -> Option<(usize, usize)> {
    let bad: Vec<usize> = (0..a.len().min(b.len())).filter(|&k| a[k] != b[k]).collect();
    bad.first().map(|&f| (bad.len(), f))
}

/// Erase, write (tag held back), verify, tag, verify. The flash must be unprotected.
fn write_image(x: &Loader, img: &[u8], rep: &mut Report) -> Result<()> {
    let mut body = img.to_vec();
    body[TAG_ADDR] = 0xFF;
    body[TAG_ADDR + 1] = 0xFF;

    // 1. chip erase: removes the boot tag first of all -> from here on the chip boots into the loader
    rep.stage("Erasing", 0.30, 0.40);
    let t0 = Instant::now();
    x.command(SPI, SPI_ERASE_CHIP, 0, 0)?;
    wait_idle(x, "chip erase", Duration::from_secs(30), |s| rep.frac(s / 8.0))?;
    wait_ready(x, "chip erase", Duration::from_secs(30))?;
    let blank = read_range(x, 0, img.len(), &mut Report { f: &mut |_| {}, lo: 0.0, hi: 0.0 })?;
    let left = blank.iter().filter(|&&b| b != 0xFF).count();
    if left != 0 {
        bail!("flash not blank after erase ({} bytes left); the camera stays in update mode, flash again", left);
    }
    rep.log(format!("erased in {:.1} s, boot tag gone", t0.elapsed().as_secs_f64()));

    // 2. write everything except the tag, skipping blank pages
    rep.stage("Writing", 0.40, 0.72);
    let t0 = Instant::now();
    let mut written = 0;
    for a in (0..img.len()).step_by(CHUNK) {
        let chunk = &body[a..a + CHUNK];
        let pages: Vec<usize> = (0..CHUNK).step_by(PAGE).filter(|&p| chunk[p..p + PAGE].iter().any(|&b| b != 0xFF)).collect();
        if let (Some(&lo), Some(&last)) = (pages.first(), pages.last()) {
            let hi = last + PAGE;
            x.write((SPI, SPI_WRITE), &chunk[lo..hi], (a + lo) as u32)?;
            written += hi - lo;
        }
        rep.frac((a + CHUNK) as f64 / img.len() as f64);
    }
    rep.log(format!("wrote {} bytes in {:.1} s", written, t0.elapsed().as_secs_f64()));

    // 3. verify the whole image (tag bytes must still be blank)
    rep.stage("Verifying", 0.72, 0.85);
    let back = read_range(x, 0, img.len(), rep)?;
    if let Some((n, first)) = first_diff(&back, &body) {
        bail!("verify failed: {} bytes differ, first at 0x{:X}. Not tagged, so the camera stays in update mode – flash again", n, first);
    }
    rep.log("verify OK");

    // 4. tag last, then verify everything once more
    rep.stage("Finishing", 0.85, 0.97);
    x.command(SPI, SPI_WRITE_TAG, 0, 0)?;
    wait_idle(x, "write boot tag", Duration::from_secs(5), |_| {})?;
    let fin = read_range(x, 0, img.len(), rep)?;
    if let Some((n, first)) = first_diff(&fin, img) {
        bail!("final verify failed: {} bytes differ, first at 0x{:X} (boot tag {})", n, first, hex(&fin[TAG_ADDR..TAG_ADDR + 2]));
    }
    rep.log("boot tag written, final verify OK");
    Ok(())
}

// --- device steps --------------------------------------------------------------------------------------------

fn wait_for(port: &str, mode: Mode, timeout: Duration) -> Result<Device> {
    let t0 = Instant::now();
    while t0.elapsed() < timeout {
        if let Some(d) = usb::find(port) {
            if d.mode == mode && (mode == Mode::Loader || d.video.is_some()) {
                return Ok(d);
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let what = if mode == Mode::Loader { "update mode" } else { "the camera" };
    bail!("port {}: {} did not show up within {} s", port, what, timeout.as_secs())
}

/// Running camera -> ROM loader. A no-op for a camera that is already there.
pub fn enter(port: &str, rep: &mut Report) -> Result<Device> {
    let dev = usb::find(port).ok_or_else(|| Error(format!("port {}: no camera found", port)))?;
    if dev.mode == Mode::Loader {
        return Ok(dev);
    }
    let video = dev.video.clone().ok_or_else(|| Error(format!("port {}: camera has no video device (uvcvideo not loaded?)", port)))?;
    rep.log(format!("switching {} to update mode", video));
    let sent = {
        let x = Mailbox::new(UvcNode::open(&video).map_err(|e| Error(format!("{}: {}", video, e)))?);
        x.command(OP_RESET_TO_UPDATE.0, OP_RESET_TO_UPDATE.1, 1, 0)
    };
    match wait_for(port, Mode::Loader, Duration::from_secs(10)) {
        Ok(d) => {
            rep.log(format!("update mode: {}", d.usb_id()));
            Ok(d)
        }
        Err(e) => match sent {
            Err(se) => bail!("the camera firmware refused to switch to update mode: {}", se),
            Ok(()) => Err(e),
        },
    }
}

/// ROM loader -> boot the flash. Returns the running camera.
pub fn reboot(port: &str, rep: &mut Report) -> Result<Device> {
    {
        let x = open_loader(port)?;
        let _ = x.command(OP_CHIP_RESET.0, OP_CHIP_RESET.1, 0, 0); // the reset can race the status read
    }
    match wait_for(port, Mode::Camera, Duration::from_secs(20)) {
        Ok(d) => {
            rep.log(format!("camera back: {} {} ({})", d.usb_id(), d.product, d.video.as_deref().unwrap_or("-")));
            Ok(d)
        }
        Err(e) => {
            if usb::find(port).map(|d| d.mode == Mode::Loader).unwrap_or(false) {
                bail!("port {}: the camera stayed in update mode – its flash has no valid firmware, flash it again", port);
            }
            Err(e)
        }
    }
}

/// Loader details of a camera that is in update mode.
pub fn loader_info(port: &str) -> Result<LoaderInfo> {
    info(&open_loader(port)?)
}

pub fn backup_dir() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share"));
    base.join("hbvflash/backups")
}

fn timestamp() -> String {
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        format!(
            "{:04}-{:02}-{:02}_{:02}{:02}{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        )
    }
}

fn save_backup(port: &str, data: &[u8], out: Option<&Path>) -> Result<PathBuf> {
    let path = match out {
        Some(p) => p.to_path_buf(),
        None => {
            let build = build_of(data).unwrap_or_else(|| "unknown".into()).replace('/', "");
            let tag = if data[TAG_ADDR..TAG_ADDR + 2] == TAG { "" } else { "_untagged" };
            backup_dir().join(format!("port{}_{}_{}{}.bin", port, timestamp(), build, tag))
        }
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, data).map_err(|e| Error(format!("{}: {}", path.display(), e)))?;
    Ok(path)
}

fn checked_loader(port: &str, rep: &mut Report) -> Result<(Loader, &'static FlashChip)> {
    let x = open_loader(port)?;
    let i = info(&x)?;
    rep.log(i.to_string());
    if !SUPPORTED_REVS.contains(&i.rev) {
        bail!("chip revision 0x{:04X} is not supported (only RTS5842 rev 0x6010 / 0x9010 is known)", i.rev);
    }
    let chip = i.chip.ok_or_else(|| Error(format!("unknown flash chip {}; not touching it", hex(&i.spi_id))))?;
    Ok((x, chip))
}

pub struct Options {
    /// save the current flash content before erasing
    pub backup: bool,
    /// rewrite even when the flash already holds exactly this image
    pub force: bool,
}

pub struct Outcome {
    pub backup: Option<PathBuf>,
    /// the camera already had exactly this image
    pub unchanged: bool,
    pub device: Device,
}

/// The whole job for one camera: update mode, backup, flash, restart.
pub fn flash_camera(port: &str, img: &Image, opts: &Options, rep: &mut Report) -> Result<Outcome> {
    rep.stage("Switching to update mode", 0.0, 0.03);
    enter(port, rep)?;

    let (x, chip) = checked_loader(port, rep)?;
    if img.data.len() > chip.size {
        bail!("image ({} KiB) is larger than the flash ({} KiB)", img.data.len() / 1024, chip.size / 1024);
    }

    rep.stage("Backing up current firmware", 0.03, 0.30);
    let current = read_range(&x, 0, chip.size, rep)?;
    let backup = if opts.backup {
        let p = save_backup(port, &current, None)?;
        rep.log(format!("backup saved: {}", p.display()));
        Some(p)
    } else {
        None
    };

    let unchanged = current[..img.data.len()] == img.data[..] && !opts.force;
    if unchanged {
        rep.log("the camera already has this firmware, nothing to write");
    } else {
        let saved = unprotect(&x, chip, rep)?;
        let r = write_image(&x, &img.data, rep);
        let rp = reprotect(&x, &saved, rep);
        r?;
        rp?;
    }
    drop(x);

    rep.stage("Restarting camera", 0.97, 1.0);
    let device = reboot(port, rep)?;
    rep.frac(1.0);
    Ok(Outcome { backup, unchanged, device })
}

/// Save the camera's flash to a file; a running camera is put back into run mode afterwards.
pub fn backup_camera(port: &str, out: Option<&Path>, rep: &mut Report) -> Result<PathBuf> {
    let was_running = usb::find(port).map(|d| d.mode == Mode::Camera).unwrap_or(false);
    rep.stage("Switching to update mode", 0.0, 0.05);
    enter(port, rep)?;
    let (x, chip) = checked_loader(port, rep)?;
    rep.stage("Reading flash", 0.05, 0.95);
    let data = read_range(&x, 0, chip.size, rep)?;
    drop(x);
    let p = save_backup(port, &data, out)?;
    rep.log(format!("saved {}", p.display()));
    if was_running {
        rep.stage("Restarting camera", 0.95, 1.0);
        reboot(port, rep)?;
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_image() -> Vec<u8> {
        let mut d = vec![0xFF; 0x20000];
        d[0] = 0x02;
        d[TAG_ADDR..TAG_ADDR + 2].copy_from_slice(&TAG);
        d[0x1002..0x1008].copy_from_slice(&RTS5842_HEADER);
        d[0x1D10..0x1D18].copy_from_slice(b"REALSIL\0");
        d[0x1D18..0x1D20].copy_from_slice(b"02/15/25");
        d[0xAE72..0xAE76].copy_from_slice(&[0xDC, 0x0B, 0x10, 0x27]);
        d
    }

    #[test]
    fn parses_valid_image() {
        let i = Image::parse(fake_image()).unwrap();
        assert_eq!(i.build.as_deref(), Some("02/15/25"));
        assert_eq!(i.usb_id, Some((0x0BDC, 0x2710)));
    }

    #[test]
    fn trims_blank_upper_half() {
        let mut d = fake_image();
        d.resize(0x40000, 0xFF);
        assert_eq!(Image::parse(d).unwrap().data.len(), 0x20000);
    }

    #[test]
    fn rejects_bad_images() {
        let mut d = fake_image();
        d[TAG_ADDR] = 0;
        assert!(Image::parse(d).is_err());
        assert!(Image::parse(vec![0; 1000]).is_err());
        let mut d = fake_image();
        d[0x1006] = 0x22;
        assert!(Image::parse(d).is_err());
    }
}
