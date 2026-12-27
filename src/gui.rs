//! The window: pick cameras, pick a firmware file, press Flash. All USB work runs on a worker thread; it reports
//! back through a channel that a GTK timer drains.
#![allow(deprecated)] // MessageDialog / FileChooserNative: kept for GTK 4.8 / libadwaita 1.2 (Debian 12, Pi OS)

use crate::flash::{self, Ev, Image, Options, Report};
use crate::udev;
use crate::usb::{self, Device, Mode};
use adw::prelude::*;
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

const APP_ID: &str = "io.github.hbvflash.HbvFlash";

enum Msg {
    Ev(usize, Ev),
    Done(String, Result<String, String>),
    AllDone,
    RuleDone(Result<(), String>),
}

#[derive(Clone, Copy, PartialEq)]
enum Job {
    Flash,
    Restart,
}

struct Ui {
    window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    rule_group: adw::PreferencesGroup,
    cams_group: adw::PreferencesGroup,
    cam_rows: RefCell<Vec<adw::ActionRow>>,
    cam_sig: RefCell<String>,
    seen: RefCell<BTreeSet<String>>,
    selected: RefCell<BTreeSet<String>>,
    fw_row: adw::ActionRow,
    image: RefCell<Option<(PathBuf, Image)>>,
    chooser: RefCell<Option<gtk::FileChooserNative>>,
    flash_btn: gtk::Button,
    progress_box: gtk::Box,
    stage: gtk::Label,
    bar: gtk::ProgressBar,
    log: gtk::TextBuffer,
    log_view: gtk::TextView,
    busy: Cell<bool>,
    job: Cell<Job>,
    job_ports: RefCell<Vec<String>>,
    results: RefCell<Vec<(String, Result<String, String>)>>,
    tx: mpsc::Sender<Msg>,
    rx: mpsc::Receiver<Msg>,
}

pub fn run() -> i32 {
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_activate(build);
    if app.run_with_args::<&str>(&[]) == glib::ExitCode::SUCCESS { 0 } else { 1 }
}

fn build(app: &adw::Application) {
    let window = adw::ApplicationWindow::builder().application(app).title("HBV Flasher").default_width(620).default_height(720).build();

    let header = adw::HeaderBar::new();
    let backups = gtk::Button::from_icon_name("folder-open-symbolic");
    backups.set_tooltip_text(Some("Open the backups folder"));
    header.pack_end(&backups);

    let page = gtk::Box::new(gtk::Orientation::Vertical, 24);
    page.set_margin_top(24);
    page.set_margin_bottom(24);
    page.set_margin_start(16);
    page.set_margin_end(16);

    // USB permission
    let rule_group = adw::PreferencesGroup::new();
    let rule_row = adw::ActionRow::builder()
        .title("USB permission needed")
        .subtitle("Flashing talks to the camera's update mode directly over USB. This needs a one-time system rule (admin password).")
        .build();
    rule_row.add_prefix(&gtk::Image::from_icon_name("dialog-warning-symbolic"));
    let rule_btn = gtk::Button::with_label("Install");
    rule_btn.set_valign(gtk::Align::Center);
    rule_btn.add_css_class("suggested-action");
    rule_row.add_suffix(&rule_btn);
    rule_group.add(&rule_row);
    page.append(&rule_group);

    // cameras
    let cams_group = adw::PreferencesGroup::builder()
        .title("Cameras")
        .description("Choose the cameras to flash. Close Autodarts and other camera apps first.")
        .build();
    page.append(&cams_group);

    // firmware
    let fw_group = adw::PreferencesGroup::builder().title("Firmware").build();
    let fw_row = adw::ActionRow::builder().title("No firmware file chosen").subtitle("A .rfw file for your camera model").build();
    let choose = gtk::Button::with_label("Choose…");
    choose.set_valign(gtk::Align::Center);
    fw_row.add_suffix(&choose);
    fw_group.add(&fw_row);
    page.append(&fw_group);

    let flash_btn = gtk::Button::with_label("Flash");
    flash_btn.add_css_class("suggested-action");
    flash_btn.add_css_class("pill");
    flash_btn.set_halign(gtk::Align::Center);
    flash_btn.set_width_request(200);
    page.append(&flash_btn);

    // progress + log
    let progress_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let stage = gtk::Label::new(None);
    stage.set_xalign(0.0);
    stage.set_wrap(true);
    let bar = gtk::ProgressBar::new();
    progress_box.append(&stage);
    progress_box.append(&bar);
    progress_box.set_visible(false);
    page.append(&progress_box);

    let log_view = gtk::TextView::builder().editable(false).monospace(true).wrap_mode(gtk::WrapMode::WordChar).build();
    log_view.add_css_class("card");
    log_view.set_top_margin(8);
    log_view.set_bottom_margin(8);
    log_view.set_left_margin(8);
    log_view.set_right_margin(8);
    let log_scroll = gtk::ScrolledWindow::builder().child(&log_view).min_content_height(160).build();
    let expander = gtk::Expander::builder().label("Details").child(&log_scroll).build();
    page.append(&expander);

    let clamp = adw::Clamp::builder().maximum_size(640).child(&page).build();
    let scroll = gtk::ScrolledWindow::builder().child(&clamp).hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).build();
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&scroll));
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&header);
    content.append(&toasts);
    window.set_content(Some(&content));

    let (tx, rx) = mpsc::channel();
    let ui = Rc::new(Ui {
        log: log_view.buffer(),
        log_view,
        window: window.clone(),
        toasts,
        rule_group,
        cams_group,
        cam_rows: RefCell::new(vec![]),
        cam_sig: RefCell::new("-".into()),
        seen: RefCell::new(BTreeSet::new()),
        selected: RefCell::new(BTreeSet::new()),
        fw_row,
        image: RefCell::new(None),
        chooser: RefCell::new(None),
        flash_btn,
        progress_box,
        stage,
        bar,
        busy: Cell::new(false),
        job: Cell::new(Job::Flash),
        job_ports: RefCell::new(vec![]),
        results: RefCell::new(vec![]),
        tx,
        rx,
    });

    ui.rule_group.set_visible(!udev::installed());
    refresh_cams(&ui);
    update_buttons(&ui);

    {
        let ui = ui.clone();
        rule_btn.connect_clicked(move |b| {
            b.set_sensitive(false);
            let tx = ui.tx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(Msg::RuleDone(udev::install()));
            });
        });
    }
    {
        let ui = ui.clone();
        choose.connect_clicked(move |_| choose_firmware(&ui));
    }
    {
        let ui = ui.clone();
        ui.flash_btn.clone().connect_clicked(move |_| confirm_flash(&ui));
    }
    {
        let ui = ui.clone();
        backups.connect_clicked(move |_| {
            let dir = flash::backup_dir();
            let _ = std::fs::create_dir_all(&dir);
            let uri = gio::File::for_path(&dir).uri();
            if gio::AppInfo::launch_default_for_uri(&uri, gio::AppLaunchContext::NONE).is_err() {
                toast(&ui, &format!("Backups are in {}", dir.display()));
            }
        });
    }
    {
        let ui = ui.clone();
        window.connect_close_request(move |_| {
            if ui.busy.get() {
                toast(&ui, "Please wait until flashing has finished");
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
    }
    {
        let ui = ui.clone();
        let tick = Cell::new(0u32);
        glib::timeout_add_local(Duration::from_millis(100), move || {
            drain(&ui);
            tick.set(tick.get() + 1);
            if tick.get() % 5 == 0 {
                refresh_cams(&ui);
            }
            glib::ControlFlow::Continue
        });
    }

    window.present();
}

fn toast(ui: &Ui, text: &str) {
    ui.toasts.add_toast(adw::Toast::new(text));
}

fn log(ui: &Ui, line: &str) {
    let mut end = ui.log.end_iter();
    ui.log.insert(&mut end, &format!("{}\n", line));
    let mark = ui.log.create_mark(None, &ui.log.end_iter(), false);
    ui.log_view.scroll_to_mark(&mark, 0.0, false, 0.0, 1.0);
    ui.log.delete_mark(&mark);
}

fn update_buttons(ui: &Ui) {
    let present: BTreeSet<String> = ui.cam_rows.borrow().iter().filter_map(|r| r.widget_name().strip_prefix("cam:").map(String::from)).collect();
    let any = ui.selected.borrow().iter().any(|p| present.contains(p));
    ui.flash_btn.set_sensitive(!ui.busy.get() && any && ui.image.borrow().is_some());
    ui.cams_group.set_sensitive(!ui.busy.get());
}

fn refresh_cams(ui: &Rc<Ui>) {
    let devs = usb::scan();
    let sig: String = devs.iter().map(|d| format!("{}|{:?}|{}|{}|{:?};", d.port, d.mode, d.usb_id(), d.serial, d.video)).collect();
    if *ui.cam_sig.borrow() == sig {
        return;
    }
    *ui.cam_sig.borrow_mut() = sig;
    for r in ui.cam_rows.borrow_mut().drain(..) {
        ui.cams_group.remove(&r);
    }
    {
        let mut seen = ui.seen.borrow_mut();
        let mut sel = ui.selected.borrow_mut();
        for d in &devs {
            if seen.insert(d.port.clone()) {
                sel.insert(d.port.clone()); // new cameras start selected
            }
        }
    }
    if devs.is_empty() {
        let row = adw::ActionRow::builder()
            .title("No HBV camera found")
            .subtitle("Plug in the camera. Cameras with a Realtek RTS58xx chip show up here.")
            .build();
        ui.cams_group.add(&row);
        ui.cam_rows.borrow_mut().push(row);
    }
    for d in devs {
        ui.cams_group.add(&cam_row(ui, &d));
    }
    update_buttons(ui);
}

fn cam_row(ui: &Rc<Ui>, d: &Device) -> adw::ActionRow {
    let mut subtitle = d.describe();
    if d.mode == Mode::Camera && !d.verified() {
        subtitle += " · not tested with this app yet";
    }
    let row = adw::ActionRow::builder().title(d.name()).subtitle(subtitle).build();
    row.set_widget_name(&format!("cam:{}", d.port));
    let check = gtk::CheckButton::new();
    check.set_active(ui.selected.borrow().contains(&d.port));
    {
        let ui = ui.clone();
        let port = d.port.clone();
        check.connect_toggled(move |c| {
            if c.is_active() {
                ui.selected.borrow_mut().insert(port.clone());
            } else {
                ui.selected.borrow_mut().remove(&port);
            }
            update_buttons(&ui);
        });
    }
    row.add_prefix(&check);
    row.set_activatable_widget(Some(&check));
    if d.mode == Mode::Loader {
        let restart = gtk::Button::with_label("Restart");
        restart.set_tooltip_text(Some("Leave update mode and start the camera's firmware"));
        restart.set_valign(gtk::Align::Center);
        let ui2 = ui.clone();
        let port = d.port.clone();
        restart.connect_clicked(move |_| start_job(&ui2, Job::Restart, vec![port.clone()], None));
        row.add_suffix(&restart);
    }
    ui.cam_rows.borrow_mut().push(row.clone());
    row
}

fn choose_firmware(ui: &Rc<Ui>) {
    let chooser = gtk::FileChooserNative::new(
        Some("Choose camera firmware"),
        Some(&ui.window),
        gtk::FileChooserAction::Open,
        Some("_Open"),
        Some("_Cancel"),
    );
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("Camera firmware (*.rfw, *.bin)"));
    filter.add_pattern("*.rfw");
    filter.add_pattern("*.RFW");
    filter.add_pattern("*.bin");
    chooser.add_filter(&filter);
    let all = gtk::FileFilter::new();
    all.set_name(Some("All files"));
    all.add_pattern("*");
    chooser.add_filter(&all);
    let ui2 = ui.clone();
    chooser.connect_response(move |c, resp| {
        if resp == gtk::ResponseType::Accept {
            if let Some(path) = c.file().and_then(|f| f.path()) {
                set_firmware(&ui2, path);
            }
        }
        *ui2.chooser.borrow_mut() = None;
    });
    chooser.show();
    *ui.chooser.borrow_mut() = Some(chooser);
}

fn set_firmware(ui: &Rc<Ui>, path: PathBuf) {
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    match Image::load(&path) {
        Ok(img) => {
            ui.fw_row.set_title(&glib::markup_escape_text(&name));
            ui.fw_row.set_subtitle(&img.summary());
            *ui.image.borrow_mut() = Some((path, img));
        }
        Err(e) => {
            *ui.image.borrow_mut() = None;
            ui.fw_row.set_title(&glib::markup_escape_text(&name));
            ui.fw_row.set_subtitle(&glib::markup_escape_text(&format!("Can't use this file: {}", e)));
            toast(ui, "That file is not a firmware for these cameras");
        }
    }
    update_buttons(ui);
}

fn selected_ports(ui: &Ui) -> Vec<String> {
    let present: Vec<String> = usb::scan().into_iter().map(|d| d.port).collect();
    present.into_iter().filter(|p| ui.selected.borrow().contains(p)).collect()
}

fn confirm_flash(ui: &Rc<Ui>) {
    let ports = selected_ports(ui);
    let Some((path, img)) = ui.image.borrow().clone() else { return };
    if ports.is_empty() {
        return;
    }
    let untested: Vec<String> = ports
        .iter()
        .filter_map(|p| usb::find(p))
        .filter(|d| d.mode == Mode::Camera && !d.verified())
        .map(|d| d.usb_id())
        .collect();
    let n = ports.len();
    let mut body = format!(
        "Firmware: {}\n{}\n\nClose Autodarts and other camera apps first. Keep the camera{} plugged in until it's done (about a minute per camera).\n\nThe current firmware of each camera is saved first, so you can go back.",
        path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
        img.summary(),
        if n == 1 { "" } else { "s" }
    );
    if !untested.is_empty() {
        body += &format!("\n\nNot tested with this app yet: {}.", untested.join(", "));
    }
    let heading = if n == 1 { "Flash 1 camera?".to_string() } else { format!("Flash {} cameras?", n) };
    let d = adw::MessageDialog::new(Some(&ui.window), Some(&heading), Some(&body));
    d.add_responses(&[("cancel", "_Cancel"), ("flash", "_Flash")]);
    d.set_response_appearance("flash", adw::ResponseAppearance::Destructive);
    d.set_default_response(Some("cancel"));
    d.set_close_response("cancel");
    let ui2 = ui.clone();
    d.connect_response(None, move |_, r| {
        if r == "flash" {
            start_job(&ui2, Job::Flash, ports.clone(), Some(img.clone()));
        }
    });
    d.present();
}

fn start_job(ui: &Rc<Ui>, job: Job, ports: Vec<String>, img: Option<Image>) {
    if ui.busy.get() {
        return;
    }
    ui.busy.set(true);
    ui.job.set(job);
    *ui.job_ports.borrow_mut() = ports.clone();
    ui.results.borrow_mut().clear();
    ui.log.set_text("");
    ui.bar.set_fraction(0.0);
    ui.stage.set_text("Starting…");
    ui.progress_box.set_visible(true);
    update_buttons(ui);

    let tx = ui.tx.clone();
    std::thread::spawn(move || {
        for (i, port) in ports.iter().enumerate() {
            let txe = tx.clone();
            let mut f = move |ev: Ev| {
                let _ = txe.send(Msg::Ev(i, ev));
            };
            let mut rep = Report::new(&mut f);
            let r = match (job, &img) {
                (Job::Flash, Some(img)) => flash::flash_camera(port, img, &Options { backup: true, force: false }, &mut rep).map(|o| {
                    let what = if o.unchanged { "already had this firmware" } else { "flashed" };
                    format!("{} – now {} ({})", what, o.device.name(), o.device.usb_id())
                }),
                _ => flash::reboot(port, &mut rep).map(|d| format!("restarted – {} ({})", d.name(), d.usb_id())),
            };
            let _ = tx.send(Msg::Done(port.clone(), r.map_err(|e| e.0)));
        }
        let _ = tx.send(Msg::AllDone);
    });
}

fn drain(ui: &Rc<Ui>) {
    let msgs: Vec<Msg> = ui.rx.try_iter().collect();
    for m in msgs {
        match m {
            Msg::Ev(i, ev) => {
                let ports = ui.job_ports.borrow();
                let n = ports.len().max(1);
                let port = ports.get(i).cloned().unwrap_or_default();
                match ev {
                    Ev::Log(s) => log(ui, &format!("[{}] {}", port, s)),
                    Ev::Stage(s) => {
                        let prefix = if n > 1 { format!("Camera {} of {} (port {}): ", i + 1, n, port) } else { format!("Port {}: ", port) };
                        ui.stage.set_text(&format!("{}{}…", prefix, s));
                        log(ui, &format!("[{}] {}", port, s));
                    }
                    Ev::Progress(p) => ui.bar.set_fraction((i as f64 + p) / n as f64),
                }
            }
            Msg::Done(port, r) => {
                match &r {
                    Ok(s) => log(ui, &format!("[{}] {}", port, s)),
                    Err(e) => log(ui, &format!("[{}] FAILED: {}", port, e)),
                }
                ui.results.borrow_mut().push((port, r));
            }
            Msg::AllDone => finish(ui),
            Msg::RuleDone(r) => {
                match r {
                    Ok(()) => toast(ui, "USB permission installed"),
                    Err(e) => toast(ui, &format!("Not installed: {}", e)),
                }
                ui.rule_group.set_visible(!udev::installed());
                // the button was disabled while pkexec ran
                if let Some(row) = ui.rule_group.first_child() {
                    set_sensitive_deep(&row, true);
                }
            }
        }
    }
}

fn set_sensitive_deep(w: &gtk::Widget, on: bool) {
    if let Some(b) = w.downcast_ref::<gtk::Button>() {
        b.set_sensitive(on);
    }
    let mut c = w.first_child();
    while let Some(ch) = c {
        set_sensitive_deep(&ch, on);
        c = ch.next_sibling();
    }
}

fn finish(ui: &Rc<Ui>) {
    ui.busy.set(false);
    *ui.cam_sig.borrow_mut() = "-".into();
    refresh_cams(ui);
    update_buttons(ui);
    let results = ui.results.borrow().clone();
    let failed: Vec<&(String, Result<String, String>)> = results.iter().filter(|(_, r)| r.is_err()).collect();
    let job = ui.job.get();
    if failed.is_empty() {
        ui.bar.set_fraction(1.0);
        let text = match job {
            Job::Flash if results.len() == 1 => "Done – the camera is flashed".to_string(),
            Job::Flash => format!("Done – {} cameras flashed", results.len()),
            Job::Restart => "Camera restarted".to_string(),
        };
        ui.stage.set_text(&text);
        toast(ui, &text);
        return;
    }
    ui.stage.set_text(&format!("{} of {} failed", failed.len(), results.len()));
    let mut body: String = failed.iter().map(|(p, r)| format!("Port {}: {}\n\n", p, r.as_ref().unwrap_err())).collect();
    if job == Job::Flash {
        body += "A camera that shows \"update mode\" can simply be flashed again. Your backups are in the folder button at the top right.";
    }
    let d = adw::MessageDialog::new(Some(&ui.window), Some("Something went wrong"), Some(body.trim_end()));
    d.add_response("ok", "_OK");
    d.present();
}
