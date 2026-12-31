#![windows_subsystem = "windows"]
mod cli;
mod export;
mod filter;
mod index;
mod scan;
mod stats;
mod treemap;
mod ui;
mod util;

fn main() {
    let code = match cli::parse(std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned())) {
        Ok(args) => cli::run(&args).unwrap_or_else(|| { ui::run(args.target); scan::finish(); 0 }),
        Err(e) => { eprintln!("{e}"); util::message(&e); 2 }
    };
    std::process::exit(code);
}
