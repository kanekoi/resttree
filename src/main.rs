#![windows_subsystem = "windows"]
#![allow(dead_code)]
mod export;
mod filter;
mod index;
mod scan;
mod stats;
mod treemap;
mod ui;
mod util;

fn main() {
    ui::run(std::env::args().nth(1));
}
