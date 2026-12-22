#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

fn main() {
    match relswap::launcher::run_with_seed("rozi-desktop.exe", "seed") {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("rozi-desktop launcher: {error}");
            std::process::exit(1);
        }
    }
}
