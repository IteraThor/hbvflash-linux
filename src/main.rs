mod cli;
mod flash;
mod gui;
mod udev;
mod usb;
mod xu;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        std::process::exit(gui::run());
    }
    std::process::exit(cli::run(&args));
}
