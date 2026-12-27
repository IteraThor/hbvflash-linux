# How flashing an RTS5842 camera works

Notes on the protocol hbvflash uses. They were worked out from the vendor's update tool
(`UvcCamDownload.exe`, function `FF_UpdateEx_Standard`), the camera firmware and a dump of the chip's mask ROM.

## The extension-unit mailbox

The Realtek bridge exposes a UVC extension unit, GUID `{1229a78c-47b4-4094-b0ce-db07386fb938}`, unit 4. It
works as an 8-byte mailbox:

| Selector | SET | GET |
| --- | --- | --- |
| `0x0A` | command packet | status packet |
| `0x0B` | write data (8 bytes per request) | read data (8 bytes per request) |

- Command packet: `[group, opcode, a0, a1, len_lo, len_hi, a2, a3]`, address = `a0 | a1<<8 | a2<<16 | a3<<24`.
  Opcode bit 7 = command, bit 6 = data flows camera → host.
- Status packet: `[state, 8, …]`. State 0 idle, 1 read data pending, 2 waiting for write data, 3 and above =
  error code of the last command (9 = failed).
- Group `0xFF` resets the mailbox to idle.

On a running camera this goes through `uvcvideo` (`UVCIOC_CTRL_QUERY` on `/dev/videoN`). In the ROM loader
`uvcvideo` can't bind (the loader has no usable streaming interface), so hbvflash sends the same UVC class requests
itself over usbfs: `bmRequestType 0x21 / 0xA1`, `bRequest SET_CUR 0x01 / GET_CUR 0x81`, `wValue selector<<8`,
`wIndex unit<<8 | interface 0`.

## Commands used

| Group:opcode | Name | Notes |
| --- | --- | --- |
| `00:07` | ResetToUpdateFW | address = mode; mode 1 leaves the magic `AA 55` at XDATA `FE9A` and resets into the loader |
| `00:09` | chip reset | in the loader: normal boot from flash |
| `00:C2` / `00:82` | XDATA read / write | |
| `02:C1` | SPI read ID | JEDEC ID, e.g. `30 85 12` = Puya, 2 Mbit |
| `02:C3` / `02:83` | SPI read / write status register | |
| `02:C2` / `02:82` | SPI read / program | up to 4 KiB per command |
| `02:04` | SPI chip erase | |
| `02:13` | write boot tag | writes `55 AA` to flash `0x0FFE` |

## Entering the loader

`00:07` with mode 1, sent to the running firmware. About half a second later the chip re-enumerates on the same
USB port as `0bda:5842` "Generic" / "USB Boot". The magic lives in RAM only: replugging the camera returns it to
normal. In the loader, `00:09` resets the chip and boots the flash again (no replug needed).

## Write protection

The flash leaves the factory with status register `0x8C` (block protection BP1|BP0 plus SRP0), and its WP#/HOLD#
pins are held low by bridge GPIOs. In that state the flash ignores both write-status and chip erase, and the ROM
doesn't report it: the erase command "succeeds" and erases nothing.

The vendor tool's unprotect sequence for chip revision `0x6010` / `0x9010` (revision =
`(FE22 & F0) << 8 | (FE21 & F0)`):

1. read XDATA `FEA0`, `FEA6`, `FEA1`, `FEA7`
2. write `FEA0 |= 01`, `FEA6 |= 01`, `FEA1 |= 0C`, `FEA7 |= 0C` (drive WP#/HOLD# high)
3. write status register `00`, wait until not busy

Afterwards: write status register `8C`, then restore the four GPIO bytes.

## Boot rule

The ROM reads two bytes at flash `0x0FFE`. If they are `55 AA` it boots the flash, otherwise it stays in the
USB loader. There is no checksum. So the safe order is:

1. chip erase (the tag goes first of all; from now on the chip always comes up in the loader)
2. verify blank
3. program the image with the two tag bytes held at `FF`, skipping blank pages
4. read back and verify everything
5. write the tag (`02:13`)
6. read back and verify again
7. reprotect, chip reset

If the process stops anywhere before step 5, the camera comes up in the loader and can simply be flashed again.

## Firmware image checks

An RTS5842 image is 128 KiB (or a 256 KiB flash dump with a blank upper half) with:

- `02` (8051 `LJMP`) at `0x0000`
- `55 AA` at `0x0FFE`
- `12 34 56 78 58 42` at `0x1002`
- the build date after `REALSIL\0` somewhere in the code
- the USB descriptors in the block `0xA000`–`0xAFFF`

## Second chip variant: 1V4 "1024P" boards (HBVCAM-F2655HD), probed 2026-12-27

Read-only `hbvflash probe 1-1` on a running camera (0bdc:0010, bcdDevice 0.01, serial HB2026110001):

| what | value | note |
|---|---|---|
| XDATA FE21/FE22 | `01 F0` | revision 0xF001, masked 0xF000 (1V3 boards: 0x6010) |
| SPI ReadID | `30 5E 12` | different flash than the 1V3 Puya `30 85 12` |
| SPI status register | `0x8C` | same factory protection as 1V3 |
| flash 0x0FFE | `22 22` | code, **not** the boot tag |
| flash 0xEFFE | `55 AA` | **boot tag lives here** on this variant |
| flash 0x1000 | `11 40 03 30 03 00 6B 21` | header; new image V0004 has `… 04 00 6C 21` |
| flash 0xEE00 | `55 A5 6A 62 …` | descriptor block: strings + `08 04 DC 0B 10 00 01 00` = 0bdc:0010 bcd 0001 |
| flash ≥ 0x10000 | read fails (state 9) in run mode | run-mode firmware addresses only 64 KiB |

Firmware file `…V0004_Fix30fps_1V4…20261221.rfw`: 64 KiB raw image, `55 AA` at 0xEFFE, build `REALSIL 12/21/26`,
descriptor block sets **0bdc:0011 bcd 0002** (the camera will change USB ID after flashing).

UvcCamDownload.exe (same binary as for 1V3) for masked revision 0xF000 (also E000/D000), unprotect 0x436370:
`FEA0|=01, FEA6|=01, FEA1|=04, FEA7|=04` (bit 0x04 instead of 0x0C) → WriteSr(00). The 0xEFFE tag-wipe path in
0x43886f is only for unmasked revisions 0xB013/0xB014, not this chip.

Round trip on port 1-1 (2026-12-27, nothing erased or written):
- **ResetToUpdateFW 00 07 mode 1 works**; loader after < 1 s as **`0bda:5829` "Generic" / "USB Boot", bcd 1.02,
  serial "2012"** → the chip is an **RTS5829**. Same XU (unit 4, same GUID, selectors 0x0A/0x0B); uvcvideo fails to
  bind (-5) as on the RTS5842, so usbfs + a udev uaccess rule for 0bda:5829 are needed.
- Loader reads: rev FE21/22 `01 F0`, GPIO FEA0..A7 `80 00 55 56 55 00 10 00`, SPI ID `30 5E 12`, SR 0x8C.
  Flash 0x80000 reads back 0x0000, 0x40000 doesn't → **flash is 512 KiB**; only 0x0000–0xFFFF is used.
- Full 512 KiB backup read twice, identical (sha256 3d9914ae…907e), build `REALSIL 11/21/26`, tag at 0xEFFE.
  The loader keeps running even though the flash tag is valid (RAM magic, as on the RTS5842).
- **00 09 chip reset → back as 0bdc:0010 in ~1 s**, no replug.

Rehearsal on port 1-1 (2026-12-27): `hbvflash selftest 1-1` (unprotect with FEA1/FEA7 |= 04 → SR 0x8C → 0x00,
4 KiB pattern at 0x7F000 written + read back, SR back to 0x8C), then `hbvflash flash 1-1 <own backup> --force`:
- **ROM chip erase (02 04) works** after the unlock: 3.2 s, image area blank, tag gone.
- SPI write (02 82) in ≤ 4 KiB commands: 57 344 bytes in 3.6 s, verify OK.
- Tag written as a plain SPI write of `55 AA` at 0xEFFE (the RTS5829 ROM's WriteTag 02 13 was not used – unknown
  what address it targets), final verify OK, SR restored to 0x8C.
- `00 09` → **booted from flash as 0bdc:0010 in ~1 s** → the RTS5829 ROM boots on the 0xEFFE tag.
  60 frames 1280x960 MJPEG OK afterwards. Whole job 39 s.

V0004 flashed on port 1-1 (2026-12-27): `hbvflash flash 1-1 …V0004…20261221.rfw` – erase 3.2 s, 55 552 bytes,
verify, tag, 38 s total. Boots as **0bdc:0011, bcdDevice 0.02, serial HB2026120001**, build 12/21/26. Same mode
list (MJPEG 1280x1024 / 1280x960 / 1920x1080 …). 1280x960 MJPEG over 300 frames: **30.01 fps, no dropped
buffers** (V0003 on ports 1-2 / 1-4: ~42 fps reported with 17 dropped buffers = broken frame timing, which is what
"Fix30fps" fixes); default JPEG ~119 KiB/frame (V0003 ~57 KiB). Picture fine. Entering update mode *from V0004*
(00 07 mode 1) is not tested yet.
Ports 1-2 and 1-4 flashed the same way right after (`hbvflash flash 1-2 1-4 …`, 77 s for both, each erase 3.1–3.2 s,
55 552 bytes, verify + tag OK) → all three cameras on V0004 (0bdc:0011). 1280x960 MJPEG, all three streaming at
once: 30.01 / 30.01 / 30.02 fps, 300/300 complete JPEGs each, ~115–124 KiB/frame. Backups of the V0003 flash:
`~/.local/share/hbvflash/backups/port1-{1,2,4}_2026-12-27_*_112126.bin`.
