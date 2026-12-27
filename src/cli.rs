//! Command line: the same jobs as the desktop app, for scripts and for people who prefer a terminal.
use crate::flash::{self, Ev, Image, Options, Report};
use crate::usb::{self, Mode};
use crate::udev;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const USAGE: &str = "\
hbvflash – firmware flasher for HBV USB cameras (Realtek RTS5842 / RTS5829)

usage:
  hbvflash                                  open the desktop app
  hbvflash list                             list the cameras and their USB ports
  hbvflash check <firmware.rfw>             check a firmware file without touching a camera
  hbvflash flash <port>... <firmware.rfw>   back up, flash and restart the cameras (port \"all\" = every camera)
        --yes                               don't ask for confirmation
        --no-backup                         don't save the current firmware first
        --force                             rewrite even if the camera already has this firmware
  hbvflash backup <port> [-o <file>]        save a camera's current firmware
  hbvflash enter <port>                     switch a camera to update mode (ROM loader)
  hbvflash info <port>                      details of a camera in update mode
  hbvflash reboot <port>                    leave update mode, start the camera's firmware
  hbvflash selftest <port>                  test unprotect + a write in the unused end of the flash
  hbvflash probe <port>                     read-only chip/flash details of any camera (for bug reports)
  hbvflash install-rule                     install the USB permission rule (needs admin rights)

<port> is the USB port as `hbvflash list` shows it, e.g. 1-2 or 3-1.4.
Backups go to ~/.local/share/hbvflash/backups/.";

fn printer() -> impl FnMut(Ev) {
    let mut last_pct = -1i64;
    move |ev| match ev {
        Ev::Log(s) => {
            if last_pct >= 0 {
                eprintln!();
                last_pct = -1;
            }
            eprintln!("  {}", s)
        }
        Ev::Stage(s) => {
            if last_pct >= 0 {
                eprintln!();
            }
            last_pct = -1;
            eprintln!("{}…", s)
        }
        Ev::Progress(p) => {
            let pct = (p * 100.0) as i64;
            if pct != last_pct {
                eprint!("\r  {:3}%", pct);
                let _ = std::io::stderr().flush();
                last_pct = pct;
            }
        }
    }
}

fn need_rule() {
    if !udev::installed() {
        eprintln!("note: the USB permission rule is not installed; run `hbvflash install-rule` first if flashing fails with \"no permission\"");
    }
}

fn ports(args: &[String]) -> Result<Vec<String>, String> {
    if args.iter().any(|a| a == "all") {
        let all: Vec<String> = usb::scan().into_iter().map(|d| d.port).collect();
        if all.is_empty() {
            return Err("no camera found".into());
        }
        return Ok(all);
    }
    for p in args {
        if usb::find(p).is_none() {
            return Err(format!("port {}: no HBV camera there (see `hbvflash list`)", p));
        }
    }
    Ok(args.to_vec())
}

fn cmd_list() {
    let devs = usb::scan();
    if devs.is_empty() {
        println!("no HBV camera found");
    }
    for d in devs {
        let video = d.video.as_deref().unwrap_or("-");
        println!("{:<8} {:<28} {}  {}", d.port, d.name(), video, d.describe());
    }
}

fn confirm(question: &str) -> bool {
    eprint!("{} [type yes]: ", question);
    let _ = std::io::stderr().flush();
    let mut s = String::new();
    std::io::stdin().read_line(&mut s).is_ok() && s.trim() == "yes"
}

fn cmd_flash(args: &[String]) -> Result<(), String> {
    let yes = args.iter().any(|a| a == "--yes");
    let backup = !args.iter().any(|a| a == "--no-backup");
    let force = args.iter().any(|a| a == "--force");
    let pos: Vec<String> = args.iter().filter(|a| !a.starts_with("--")).cloned().collect();
    let (file, ports_args) = pos.split_last().ok_or("flash needs ports and a firmware file")?;
    if ports_args.is_empty() {
        return Err("flash needs at least one port (or \"all\")".into());
    }
    let img = Image::load(Path::new(file)).map_err(|e| e.0)?;
    let ports = ports(ports_args)?;
    eprintln!("firmware {}: {}", file, img.summary());
    for p in &ports {
        let d = usb::find(p).unwrap();
        eprintln!("  {}  {}  {}", p, d.name(), d.describe());
        if d.mode == Mode::Camera && !d.verified() {
            eprintln!("  warning: {} has not been tested with hbvflash yet", d.usb_id());
        }
    }
    need_rule();
    if !yes && !confirm(&format!("Flash {} camera(s)? Close Autodarts first and don't unplug them meanwhile.", ports.len())) {
        return Err("aborted, nothing changed".into());
    }
    let mut failed = 0;
    for p in &ports {
        eprintln!("== port {} ==", p);
        let mut f = printer();
        match flash::flash_camera(p, &img, &Options { backup, force }, &mut Report::new(&mut f)) {
            Ok(o) => {
                eprintln!("\nport {}: {} ({})", p, if o.unchanged { "already up to date" } else { "flashed" }, o.device.describe());
                if let Some(b) = o.backup {
                    eprintln!("  previous firmware saved as {}", b.display());
                }
            }
            Err(e) => {
                failed += 1;
                eprintln!("\nport {}: FAILED: {}", p, e);
            }
        }
    }
    if failed > 0 {
        return Err(format!("{} of {} camera(s) failed", failed, ports.len()));
    }
    Ok(())
}

fn one_port(args: &[String]) -> Result<String, String> {
    let p = args.first().ok_or("missing <port>")?;
    Ok(ports(std::slice::from_ref(p))?.remove(0))
}

pub fn run(args: &[String]) -> i32 {
    let cmd = args[0].as_str();
    let rest = &args[1..];
    let mut f = printer();
    let r: Result<(), String> = match cmd {
        "list" => {
            cmd_list();
            Ok(())
        }
        "check" => rest
            .first()
            .ok_or_else(|| "missing <firmware.rfw>".to_string())
            .and_then(|p| Image::load(Path::new(p)).map_err(|e| e.0))
            .map(|i| println!("OK: {}", i.summary())),
        "flash" => cmd_flash(rest),
        "backup" => one_port(rest).and_then(|p| {
            let out = rest.iter().position(|a| a == "-o").and_then(|i| rest.get(i + 1)).map(PathBuf::from);
            need_rule();
            flash::backup_camera(&p, out.as_deref(), &mut Report::new(&mut f)).map(|_| ()).map_err(|e| e.0)
        }),
        "enter" => one_port(rest).and_then(|p| {
            need_rule();
            flash::enter(&p, &mut Report::new(&mut f)).map(|_| ()).map_err(|e| e.0)
        }),
        "info" => one_port(rest).and_then(|p| flash::loader_info(&p).map(|i| println!("{}", i)).map_err(|e| e.0)),
        "reboot" => one_port(rest).and_then(|p| flash::reboot(&p, &mut Report::new(&mut f)).map(|_| ()).map_err(|e| e.0)),
        "selftest" => one_port(rest).and_then(|p| {
            need_rule();
            flash::selftest(&p, &mut Report::new(&mut f)).map(|_| println!("selftest OK")).map_err(|e| e.0)
        }),
        "probe" => one_port(rest).and_then(|p| flash::probe(&p).map(|l| l.iter().for_each(|s| println!("{}", s))).map_err(|e| e.0)),
        "install-rule" => udev::install().map(|_| println!("installed {}", udev::RULE_PATH)),
        "-h" | "--help" | "help" => {
            println!("{}", USAGE);
            Ok(())
        }
        "--version" => {
            println!("hbvflash {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => Err(format!("unknown command {:?}\n\n{}", cmd, USAGE)),
    };
    match r {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {}", e);
            1
        }
    }
}
