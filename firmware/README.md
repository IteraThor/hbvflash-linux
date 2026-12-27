# Firmware

One folder per camera model. Flash a file with the **HBV Flasher** window or with
`hbvflash flash <port> <file>`. hbvflash refuses a file that doesn't match the camera's chip.

## HBVCAM-F2655HD-1V4

"Autodarts DIY Cam", 1V4 1024P board, Realtek RTS5829.

| File | Version | Build | USB ID after flashing | sha256 |
| --- | --- | --- | --- | --- |
| `HBVCAM-F2655HD-Autodarts DIY Cam-V0004_Fix30fps_1V4-…-20261221.rfw` | V0004 | 12/21/26 | `0bdc:0011` | `859090e018476ae030349d5b0105f71cb136c2843339a9e67da33f20ce3b5ae5` |

V0004 fixes the frame rate: V0003 (`0bdc:0010`) delivers uneven frames at 1280×960, while V0004 gives a steady
30 fps. Tested on three cameras, V0003 → V0004.

Before it writes anything, hbvflash saves a backup of each camera's current firmware to
`~/.local/share/hbvflash/backups/`. You can flash that backup to go back.
