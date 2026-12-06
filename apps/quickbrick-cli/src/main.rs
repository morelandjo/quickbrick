//! QuickBrick command-line tool (layer 3): conversion, validation, library and MCP entry points.

use std::process::ExitCode;

const USAGE: &str = "\
quickbrick-cli - QuickBrick command-line tool

USAGE:
    quickbrick-cli [--version] <SUBCOMMAND>

PLANNED SUBCOMMANDS (not implemented yet):
    convert     Convert between model file formats
    validate    Check a model for invalid or colliding parts
    library     Manage the LDraw parts library
    mcp         Run the MCP server
    help        Print this message
";

fn run(args: &[String]) -> ExitCode {
    match args.first().map(String::as_str) {
        Some("--version" | "-V") => {
            println!("quickbrick-cli {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        None | Some("help" | "--help" | "-h") => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Some(cmd @ ("convert" | "validate" | "library" | "mcp")) => {
            eprintln!("quickbrick-cli: '{cmd}' is not implemented yet");
            ExitCode::FAILURE
        }
        Some(other) => {
            eprintln!("quickbrick-cli: unknown argument '{other}'\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    run(&args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_and_version_succeed() {
        assert_eq!(run(&["help".into()]), ExitCode::SUCCESS);
        assert_eq!(run(&["--version".into()]), ExitCode::SUCCESS);
        assert_eq!(run(&["bogus".into()]), ExitCode::from(2));
    }
}
