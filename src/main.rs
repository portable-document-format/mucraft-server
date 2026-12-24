use mucraft_server::{run, Config};
use std::process::exit;

#[global_allocator]
static ALLOC: mucraft_alloc::Alloc = mucraft_alloc::Alloc;

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.iter().any(|a| a == "--help" || a == "-h") {
        println!("usage: mucraft-server [SETTINGS]\n\nEach setting can be given in the environment too: API_PORT for --api-port.\n\n{}", Config::help());
        return;
    }
    let config = Config::read(&argv).unwrap_or_else(|e| {
        eprintln!("error: {e}");
        exit(2)
    });
    if let Err(e) = run(config) {
        eprintln!("error: {e}");
        exit(1)
    }
}
