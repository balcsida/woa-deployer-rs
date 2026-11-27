fn main() -> std::process::ExitCode {
    woa_deployer::cli::main(std::env::args().skip(1).collect())
}
