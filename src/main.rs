#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use clap::Parser;

fn main() {
    let cli = aigraph::cli::Cli::parse();
    aigraph::guard::init();
    // detect-changes extracts on the calling thread: give it the same stack as the workers.
    let main = std::thread::Builder::new().stack_size(aigraph::guard::STACK).spawn(move || aigraph::cli::main_with(cli));
    std::process::exit(main.ok().and_then(|t| t.join().ok()).unwrap_or(1));
}
