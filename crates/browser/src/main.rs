#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

// Scripts allocate many small objects; this allocator is faster at that.
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod download;
mod icons;
mod images;
mod internal;
mod page;
mod paint;
mod sandbox;
mod ui;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = ui::run(args) {
        eprintln!("rhyzen: {e}");
        std::process::exit(1);
    }
}
