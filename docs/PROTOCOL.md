# How flashing an RTS5842 camera works

Notes on the protocol hbvflash uses. They were worked out from the Windows update tool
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
