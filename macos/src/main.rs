fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.is_empty() {
        std::process::exit(rfd::cli::run_cli(&args));
    }
    #[cfg(target_os = "macos")]
    {
        std::process::exit(rfd::mac::run_gui());
    }
}
