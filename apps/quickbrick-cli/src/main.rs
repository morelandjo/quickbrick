//! QuickBrick command-line tool (layer 3): conversion, validation, library and MCP entry points.

mod connectivity;

use quickbrick_connect::ConnectorKind;
use quickbrick_ldraw::{
    DownloadProgress, PartIndex, download_ldraw_library, download_shadow_library, locate_library,
    locate_shadow_library, use_existing_library,
};
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "\
quickbrick-cli - QuickBrick command-line tool

USAGE:
    quickbrick-cli [--version] <SUBCOMMAND>

SUBCOMMANDS:
    library fetch [--dest DIR] [--existing PATH] [--no-shadow]
                Download the official LDraw library and LDCad Shadow Library,
                or validate an existing local LDraw folder/zip
    connectivity <PART> [--library PATH] [--shadow PATH]
                Print a part's connectors (LDCad shadow data, else inferred)
    convert     Convert between model file formats (planned)
    validate    Check a model for invalid or colliding parts (planned)
    mcp         Run the MCP server (planned)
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
        Some("library") => run_library(&args[1..]),
        Some("connectivity") => run_connectivity(&args[1..]),
        Some(cmd @ ("convert" | "validate" | "mcp")) => {
            eprintln!("quickbrick-cli: '{cmd}' is not implemented yet");
            ExitCode::FAILURE
        }
        Some(other) => {
            eprintln!("quickbrick-cli: unknown argument '{other}'\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn run_library(args: &[String]) -> ExitCode {
    match args.first().map(String::as_str) {
        Some("fetch") => run_library_fetch(&args[1..]),
        Some("help" | "--help" | "-h") | None => {
            println!("USAGE: quickbrick-cli library fetch [--dest DIR] [--existing PATH] [--no-shadow]");
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("quickbrick-cli library: unknown subcommand '{other}'");
            ExitCode::from(2)
        }
    }
}

fn run_library_fetch(args: &[String]) -> ExitCode {
    let mut dest_dir = PathBuf::from("ldraw");
    let mut existing: Option<PathBuf> = None;
    let mut fetch_shadow = true;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dest" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("quickbrick-cli library fetch: missing path after --dest");
                    return ExitCode::from(2);
                };
                dest_dir = PathBuf::from(val);
                i += 2;
            }
            "--existing" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("quickbrick-cli library fetch: missing path after --existing");
                    return ExitCode::from(2);
                };
                existing = Some(PathBuf::from(val));
                i += 2;
            }
            "--no-shadow" => {
                fetch_shadow = false;
                i += 1;
            }
            other => {
                eprintln!("quickbrick-cli library fetch: unknown option '{other}'");
                return ExitCode::from(2);
            }
        }
    }

    if let Some(path) = existing {
        match use_existing_library(&path) {
            Ok(source) => {
                println!("Using existing LDraw library at {}", source.path().display());
                return ExitCode::SUCCESS;
            }
            Err(err) => {
                eprintln!("quickbrick-cli library fetch: {err}");
                return ExitCode::FAILURE;
            }
        }
    }

    let report = |label: &'static str| {
        let mut last_mib = 0u64;
        move |p: DownloadProgress| {
            let mib = p.downloaded_bytes / (1024 * 1024);
            if mib > last_mib {
                last_mib = mib;
                match p.total_bytes {
                    Some(total) => eprintln!("{label}: {mib} / {} MiB", total / (1024 * 1024)),
                    None => eprintln!("{label}: {mib} MiB"),
                }
            }
        }
    };

    match download_ldraw_library(&dest_dir, report("LDraw complete.zip")) {
        Ok(res) => println!(
            "Saved {} ({:.1} MiB{})",
            res.path.display(),
            res.bytes as f64 / (1024.0 * 1024.0),
            if res.resumed { ", resumed" } else { "" }
        ),
        Err(err) => {
            eprintln!("quickbrick-cli library fetch: failed to download LDraw library: {err}");
            return ExitCode::FAILURE;
        }
    }

    if fetch_shadow {
        match download_shadow_library(&dest_dir, report("LDCad Shadow Library")) {
            Ok(res) => println!(
                "Saved {} ({:.1} MiB{})",
                res.path.display(),
                res.bytes as f64 / (1024.0 * 1024.0),
                if res.resumed { ", resumed" } else { "" }
            ),
            Err(err) => {
                eprintln!("quickbrick-cli library fetch: failed to download shadow library: {err}");
                return ExitCode::FAILURE;
            }
        }
    }

    ExitCode::SUCCESS
}

fn run_connectivity(args: &[String]) -> ExitCode {
    let mut part: Option<&str> = None;
    let mut library: Option<PathBuf> = None;
    let mut shadow_path: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            flag @ ("--library" | "--shadow") => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("quickbrick-cli connectivity: missing path after {flag}");
                    return ExitCode::from(2);
                };
                if flag == "--library" {
                    library = Some(PathBuf::from(val));
                } else {
                    shadow_path = Some(PathBuf::from(val));
                }
                i += 2;
            }
            other if part.is_none() && !other.starts_with('-') => {
                part = Some(other);
                i += 1;
            }
            other => {
                eprintln!("quickbrick-cli connectivity: unexpected argument '{other}'");
                return ExitCode::from(2);
            }
        }
    }

    let Some(part) = part else {
        eprintln!("USAGE: quickbrick-cli connectivity <PART> [--library PATH] [--shadow PATH]");
        return ExitCode::from(2);
    };
    let Some(source) = locate_library(library.as_deref()) else {
        eprintln!("quickbrick-cli connectivity: no LDraw library found (try library fetch or --library)");
        return ExitCode::FAILURE;
    };
    let index = match PartIndex::build(source) {
        Ok(index) => index,
        Err(err) => {
            eprintln!("quickbrick-cli connectivity: {err}");
            return ExitCode::FAILURE;
        }
    };
    let shadow = locate_shadow_library(shadow_path.as_deref());
    if shadow.is_none() {
        eprintln!("quickbrick-cli connectivity: no LDCad Shadow Library found; using inference only");
    }

    match connectivity::part_connectivity(&index, shadow.as_ref(), part) {
        Ok(conn) => {
            println!(
                "{}: {:?}, {} connector(s)",
                conn.part.as_str(),
                conn.source,
                conn.connectors.len()
            );
            for c in &conn.connectors {
                let kind = match &c.kind {
                    ConnectorKind::Generic(name) => name.clone(),
                    other => format!("{other:?}"),
                };
                let p = c.position;
                println!(
                    "  {kind} {:?} pos=({}, {}, {}) r={} len={}",
                    c.gender, p.x, p.y, p.z, c.radius, c.length
                );
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("quickbrick-cli connectivity: {err}");
            ExitCode::FAILURE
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
        assert_eq!(run(&["library".into(), "help".into()]), ExitCode::SUCCESS);
        assert_eq!(run(&["connectivity".into()]), ExitCode::from(2));
    }
}
