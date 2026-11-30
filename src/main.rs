use std::process::ExitCode;

fn version() -> &'static str {
    option_env!("HANDY_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}

const USAGE: &str = "\
handy — extract and compress archives with one command

usage:
  handy version          print the version
  handy help             show this help
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("version" | "-V" | "--version") => {
            println!("handy {}", version());
            ExitCode::SUCCESS
        }
        None | Some("help" | "-h" | "--help") => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("handy: unknown command {other:?}\n\n{USAGE}");
            ExitCode::from(1)
        }
    }
}
