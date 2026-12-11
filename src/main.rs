use std::process::ExitCode;

fn main() -> ExitCode {
    ExitCode::from(get_over_herdr::cli::run() as u8)
}
