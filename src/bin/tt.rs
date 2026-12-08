fn main() {
    let args: Vec<String> = std::env::args().collect();
    std::process::exit(tinytrack::cli::main_with_args(&args));
}
