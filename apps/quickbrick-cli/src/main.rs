//! QuickBrick command-line tool (layer 3): conversion, validation, library and MCP entry points.

mod connectivity;
mod render;

use quickbrick_connect::{
    CollisionWorld, ConnectorKind, DEFAULT_INWARD_TOLERANCE, Obb, body_bounds, resolve_connectivity,
};
use quickbrick_core::{Affine3A, ColorId, Model, PartId};
#[cfg(test)]
use quickbrick_ldraw::open_model_bytes;
use quickbrick_ldraw::{
    CustomParts, DownloadProgress, LibrarySource, ModelFormat, OverlayResolver, PartIndex, collect_custom_parts,
    default_mesh_cache_dir, download_ldraw_library, download_shadow_library, flatten_part, locate_library,
    locate_shadow_library, normalise_part_key, open_any_model_bytes, open_any_model_with_custom_parts, parse_bytes,
    save_model_mpd_with_custom_parts, try_write_document, use_existing_library,
};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "\
quickbrick-cli - QuickBrick command-line tool

USAGE:
    quickbrick-cli [--version] <SUBCOMMAND>

SUBCOMMANDS:
    convert <INPUT> <OUTPUT> [--flatten]
                Convert or normalise an LDraw .ldr/.mpd file
    validate <INPUT> [--library PATH]
                Parse an LDraw model and check for missing parts or collisions
    library fetch [--dest DIR] [--existing PATH] [--no-shadow]
                Download the official LDraw library and LDCad Shadow Library,
                or validate an existing local LDraw folder/zip
    library status [--path PATH]
                Show the located LDraw library, part counts, LDConfig colours, and cache path
    connectivity <PART> [--library PATH] [--shadow PATH]
                Print a part's connectors (LDCad shadow data, else inferred)
    mcp [--library PATH] [--model PATH] [--root DIR]
                Run the stdio MCP server over core model commands; --root confines
                the model paths its tools may read and write to DIR
    render <INPUT> <OUTPUT.png> [--width PX] [--height PX] [--samples N] [--bounces N]
           [--backend auto|gpu|igpu|cpu] [--studio light|dark|warm|three_point|daylight]
           [--background cyclorama|solid|environment] [--bg-color HEX] [--exposure EV]
           [--key-strength F] [--light-angle DEG] [--light-height DEG] [--shadow-softness F]
           [--ambient F] [--brick-seams F] [--hdri PATH] [--hdri-rotation DEG] [--no-floor]
           [--library PATH]
                Render a model to a path-traced PNG image (GPU compute or CPU fallback);
                `quickbrick-cli render --help` describes each option and its default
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
        Some("convert") => run_convert(&args[1..]),
        Some("validate") => run_validate(&args[1..]),
        Some("library") => run_library(&args[1..]),
        Some("connectivity") => run_connectivity(&args[1..]),
        Some("mcp") => run_mcp(&args[1..]),
        Some("render") => render::run_render(&args[1..]),
        Some(other) => {
            eprintln!("quickbrick-cli: unknown argument '{other}'\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn run_convert(args: &[String]) -> ExitCode {
    let mut positional: Vec<&str> = Vec::new();
    let mut flatten = false;

    for arg in args {
        match arg.as_str() {
            "--flatten" => flatten = true,
            "help" | "--help" | "-h" => {
                println!("USAGE: quickbrick-cli convert <INPUT> <OUTPUT> [--flatten]");
                return ExitCode::SUCCESS;
            }
            s if s.starts_with('-') => {
                eprintln!("quickbrick-cli convert: unknown option '{s}'");
                return ExitCode::from(2);
            }
            s => positional.push(s),
        }
    }

    if positional.len() != 2 {
        eprintln!("USAGE: quickbrick-cli convert <INPUT> <OUTPUT> [--flatten]");
        return ExitCode::from(2);
    }

    let input_path = Path::new(positional[0]);
    let output_path = Path::new(positional[1]);
    let bytes = match fs::read(input_path) {
        Ok(b) => b,
        Err(err) => {
            eprintln!("quickbrick-cli convert: failed to read {}: {err}", input_path.display());
            return ExitCode::FAILURE;
        }
    };

    let input_name = input_path.file_name().and_then(|s| s.to_str());
    let output_name = output_path.file_name().and_then(|s| s.to_str()).unwrap_or("model.mpd");

    let is_imported = ModelFormat::from_path(input_path).is_some_and(ModelFormat::is_imported_read_only);
    let text = if flatten || is_imported {
        // Keep custom-part geometry: embedded MPD part blocks, and `.io` geometry from
        // `model2.ldr`. Convert has no library, so every placed `.io` part is a candidate; only
        // those Studio stored a `model2.ldr` block for are extracted.
        match open_any_model_with_custom_parts(&bytes, input_name, |_| false) {
            Ok((model, _, custom_parts)) => {
                match save_model_mpd_with_custom_parts(&model, output_name, &custom_parts) {
                    Ok(text) => text,
                    Err(err) => {
                        eprintln!("quickbrick-cli convert: {err}");
                        return ExitCode::FAILURE;
                    }
                }
            }
            Err(err) => {
                eprintln!("quickbrick-cli convert: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        match parse_bytes(&bytes, input_name) {
            Ok(doc) => match try_write_document(&doc) {
                Ok(text) => text,
                Err(_) => {
                    eprintln!("quickbrick-cli convert: document contains a non-finite number and cannot be written");
                    return ExitCode::FAILURE;
                }
            },
            Err(err) => {
                eprintln!("quickbrick-cli convert: {err}");
                return ExitCode::FAILURE;
            }
        }
    };

    if let Err(err) = fs::write(output_path, text) {
        eprintln!(
            "quickbrick-cli convert: failed to write {}: {err}",
            output_path.display()
        );
        return ExitCode::FAILURE;
    }

    println!("Converted {} -> {}", input_path.display(), output_path.display());
    ExitCode::SUCCESS
}

fn run_validate(args: &[String]) -> ExitCode {
    let mut input: Option<PathBuf> = None;
    let mut library_path: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "help" | "--help" | "-h" => {
                println!("USAGE: quickbrick-cli validate <INPUT> [--library PATH]");
                return ExitCode::SUCCESS;
            }
            "--library" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("quickbrick-cli validate: missing path after --library");
                    return ExitCode::from(2);
                };
                library_path = Some(PathBuf::from(val));
                i += 2;
            }
            s if s.starts_with('-') => {
                eprintln!("quickbrick-cli validate: unknown option '{s}'");
                return ExitCode::from(2);
            }
            s => {
                if input.is_some() {
                    eprintln!("quickbrick-cli validate: unexpected extra argument '{s}'");
                    return ExitCode::from(2);
                }
                input = Some(PathBuf::from(s));
                i += 1;
            }
        }
    }

    let Some(input_path) = input else {
        eprintln!("USAGE: quickbrick-cli validate <INPUT> [--library PATH]");
        return ExitCode::from(2);
    };

    let bytes = match fs::read(&input_path) {
        Ok(b) => b,
        Err(err) => {
            eprintln!(
                "quickbrick-cli validate: failed to read {}: {err}",
                input_path.display()
            );
            return ExitCode::FAILURE;
        }
    };
    let input_name = input_path.file_name().and_then(|s| s.to_str());
    let (model, format) = match open_any_model_bytes(&bytes, input_name) {
        Ok(m) => m,
        Err(err) => {
            eprintln!("INVALID {}: {err}", input_path.display());
            return ExitCode::FAILURE;
        }
    };

    let lib_source = match &library_path {
        Some(p) => match LibrarySource::from_path(p) {
            Ok(src) => Some(src),
            Err(err) => {
                eprintln!("quickbrick-cli validate: {err}");
                return ExitCode::FAILURE;
            }
        },
        None => locate_library(None),
    };

    let raw_bytes = matches!(format, ModelFormat::StudioIo | ModelFormat::Mpd | ModelFormat::Ldr)
        .then_some((format, bytes.as_slice()));
    validate_with_library_and_io(&input_path, &model, lib_source, raw_bytes)
}

#[cfg(test)]
fn validate_with_library(input_path: &Path, model: &Model, lib_source: Option<LibrarySource>) -> ExitCode {
    validate_with_library_and_io(input_path, model, lib_source, None)
}

/// Check `model` for missing parts, parts that fail to flatten, and collisions against
/// `lib_source`. A missing library is an error: without one nothing can be checked, so the
/// model must not be reported as valid.
fn validate_with_library_and_io(
    input_path: &Path,
    model: &Model,
    lib_source: Option<LibrarySource>,
    source_bytes: Option<(ModelFormat, &[u8])>,
) -> ExitCode {
    let Some(source) = lib_source else {
        eprintln!(
            "quickbrick-cli validate: no LDraw library found; pass --library PATH, set LDRAWDIR, \
             or run `quickbrick-cli library fetch`"
        );
        println!(
            "INVALID {}: no LDraw library to check parts against",
            input_path.display()
        );
        return ExitCode::FAILURE;
    };

    let index = match PartIndex::build(source) {
        Ok(index) => index,
        Err(err) => {
            eprintln!("quickbrick-cli validate: failed to index library: {err}");
            return ExitCode::FAILURE;
        }
    };

    let custom_parts: CustomParts = match source_bytes {
        Some((format, raw)) => collect_custom_parts(raw, format, model, |key| index.get(key).is_some()),
        None => CustomParts::new(),
    };
    let part_resolver = OverlayResolver {
        overlay: &custom_parts,
        base: &index,
    };

    // Shadow-first connectivity (D5) when the LDCad Shadow Library is installed; inference otherwise.
    let shadow = locate_shadow_library(None);
    let resolver = connectivity::LibrarySnapResolver {
        index: &index,
        shadow: shadow.as_ref(),
    };

    let mut missing_parts = 0usize;
    let mut flatten_errors = 0usize;
    let mut collisions = 0usize;
    let mut world = CollisionWorld::new();
    let mut body_cache: HashMap<String, Result<Option<(quickbrick_core::Vec3, quickbrick_core::Vec3)>, String>> =
        HashMap::new();

    for placement in model.placements() {
        let part = placement.part.as_str();
        let key = normalise_part_key(part);
        if index.get(part).is_none() && !custom_parts.contains_key(&key) {
            eprintln!("missing part: {part}");
            missing_parts += 1;
            continue;
        }
        let cached = body_cache.entry(key).or_insert_with(|| {
            let mesh = flatten_part(part, ColorId::MAIN, &part_resolver).map_err(|e| e.to_string())?;
            let Some((min, max)) = mesh.bounds else {
                return Ok(None);
            };
            let refs: Vec<(PartId, Affine3A)> = mesh
                .subfile_refs
                .iter()
                .map(|s| (s.part.clone(), s.transform))
                .collect();
            let conn = resolve_connectivity(placement.part.clone(), Some(&resolver), &refs, Some((min, max)), None);
            Ok(Some(body_bounds(min, max, &conn)))
        });
        let (min, max) = match cached {
            Ok(Some(bounds)) => *bounds,
            Ok(None) => continue,
            Err(err) => {
                eprintln!("flatten error: {part}: {err}");
                flatten_errors += 1;
                continue;
            }
        };
        let obb = Obb::from_local_bounds(min, max, placement.transform, DEFAULT_INWARD_TOLERANCE);
        collisions += world.query_colliding(&obb, Some(placement.id)).len();
        world.insert(placement.id, obb);
    }

    let valid = missing_parts == 0 && flatten_errors == 0 && collisions == 0;
    println!(
        "{} {}: {} placement(s), {} missing part(s), {} flatten error(s), {} collision(s)",
        if valid { "OK" } else { "INVALID" },
        input_path.display(),
        model.len(),
        missing_parts,
        flatten_errors,
        collisions
    );

    if valid { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn run_library(args: &[String]) -> ExitCode {
    match args.first().map(String::as_str) {
        Some("fetch") => run_library_fetch(&args[1..]),
        Some("status") => run_library_status(&args[1..]),
        Some("help" | "--help" | "-h") | None => {
            println!("USAGE: quickbrick-cli library <fetch|status> [OPTIONS]");
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("quickbrick-cli library: unknown subcommand '{other}'");
            ExitCode::from(2)
        }
    }
}

fn run_library_status(args: &[String]) -> ExitCode {
    let mut explicit: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--path" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("quickbrick-cli library status: missing path after --path");
                    return ExitCode::from(2);
                };
                explicit = Some(PathBuf::from(val));
                i += 2;
            }
            "help" | "--help" | "-h" => {
                println!("USAGE: quickbrick-cli library status [--path PATH]");
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("quickbrick-cli library status: unknown option '{other}'");
                return ExitCode::from(2);
            }
        }
    }

    let Some(source) = locate_library(explicit.as_deref()) else {
        println!("Library: not found (run `quickbrick-cli library fetch`)");
        println!("Cache dir: {}", default_mesh_cache_dir().display());
        return ExitCode::FAILURE;
    };

    let kind_str = match &source {
        LibrarySource::Zip(_) => "zip",
        LibrarySource::Folder(_) => "folder",
    };
    let path_display = source.path().display().to_string();

    match PartIndex::build(source) {
        Ok(index) => {
            let parts = index.parts().count();
            let total = index.len();
            let colors = index.load_color_table().map(|t| t.len()).unwrap_or(0);
            println!("Library ({kind_str}): {path_display}");
            println!("Entries: {total} total ({parts} parts)");
            let dups = index.duplicates();
            if !dups.is_empty() {
                println!("Duplicates skipped: {}", dups.len());
                for dup in dups.iter().take(10) {
                    println!(
                        "  - {}: kept {}, skipped {}",
                        dup.id.as_str(),
                        dup.winner_path,
                        dup.loser_path
                    );
                }
                if dups.len() > 10 {
                    println!("  ... and {} more", dups.len() - 10);
                }
            }
            println!("LDConfig colours: {colors}");
            println!("Cache dir: {}", default_mesh_cache_dir().display());
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("quickbrick-cli library status: failed to index {path_display}: {err}");
            ExitCode::FAILURE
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

fn run_mcp(args: &[String]) -> ExitCode {
    let mut library_path: Option<PathBuf> = None;
    let mut model_path: Option<PathBuf> = None;
    let mut root: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "help" | "--help" | "-h" => {
                println!("USAGE: quickbrick-cli mcp [--library PATH] [--model PATH] [--root DIR]");
                return ExitCode::SUCCESS;
            }
            "--library" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("quickbrick-cli mcp: missing path after --library");
                    return ExitCode::from(2);
                };
                library_path = Some(PathBuf::from(val));
                i += 2;
            }
            "--model" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("quickbrick-cli mcp: missing path after --model");
                    return ExitCode::from(2);
                };
                model_path = Some(PathBuf::from(val));
                i += 2;
            }
            "--root" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("quickbrick-cli mcp: missing directory after --root");
                    return ExitCode::from(2);
                };
                let dir = PathBuf::from(val);
                if !dir.is_dir() {
                    eprintln!("quickbrick-cli mcp: --root {} is not a directory", dir.display());
                    return ExitCode::from(2);
                }
                root = Some(dir);
                i += 2;
            }
            other => {
                eprintln!("quickbrick-cli mcp: unknown option '{other}'");
                return ExitCode::from(2);
            }
        }
    }

    let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("quickbrick-cli mcp: failed to start runtime: {err}");
            return ExitCode::FAILURE;
        }
    };

    match rt.block_on(quickbrick_mcp::serve_stdio(library_path, model_path, root)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("quickbrick-cli mcp: {err}");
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
    use std::time::{SystemTime, UNIX_EPOCH};

    fn fixture_path(rel: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../crates/ldraw/tests/fixtures")
            .join(rel)
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("quickbrick_cli_{tag}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn help_and_version_succeed() {
        assert_eq!(run(&["help".into()]), ExitCode::SUCCESS);
        assert_eq!(run(&["--version".into()]), ExitCode::SUCCESS);
        assert_eq!(run(&["bogus".into()]), ExitCode::from(2));
        assert_eq!(run(&["library".into(), "help".into()]), ExitCode::SUCCESS);
        assert_eq!(run(&["connectivity".into()]), ExitCode::from(2));
        assert_eq!(run(&["mcp".into(), "--help".into()]), ExitCode::SUCCESS);
        assert_eq!(run(&["mcp".into(), "--root".into()]), ExitCode::from(2));
        assert_eq!(
            run(&["mcp".into(), "--root".into(), "/nonexistent/quickbrick-root".into()]),
            ExitCode::from(2)
        );
    }

    #[test]
    fn convert_and_validate_work_on_fixtures() {
        let dir = temp_dir("convert");
        let input = fixture_path("multi_part.mpd");
        let out = dir.join("flattened.mpd");

        assert_eq!(
            run(&[
                "convert".into(),
                input.to_string_lossy().into_owned(),
                out.to_string_lossy().into_owned(),
                "--flatten".into(),
            ]),
            ExitCode::SUCCESS
        );
        assert!(out.exists());

        // Validate against a synthetic library containing 3001.dat and 3003.dat.
        let lib = dir.join("lib");
        fs::create_dir_all(lib.join("parts")).unwrap();
        fs::write(
            lib.join("parts/3001.dat"),
            "0 Brick 2x4\n3 16 -40 0 -20 40 0 -20 40 24 20\n",
        )
        .unwrap();
        fs::write(
            lib.join("parts/3003.dat"),
            "0 Brick 2x2\n3 16 -20 0 -20 20 0 -20 20 24 20\n",
        )
        .unwrap();
        fs::write(
            lib.join("LDConfig.ldr"),
            "0 !COLOUR Red CODE 4 VALUE #C91A09 EDGE #333333\n",
        )
        .unwrap();

        // simple_model.ldr has two stacked 3001.dat bricks (0 collisions) -> SUCCESS.
        let simple = fixture_path("simple_model.ldr");
        assert_eq!(
            run(&[
                "validate".into(),
                simple.to_string_lossy().into_owned(),
                "--library".into(),
                lib.to_string_lossy().into_owned(),
            ]),
            ExitCode::SUCCESS
        );

        // flattened multi_part.mpd has an overlapping 3003.dat (x=-20..20) and 3001.dat (x=0..80) -> FAILURE.
        assert_eq!(
            run(&[
                "validate".into(),
                out.to_string_lossy().into_owned(),
                "--library".into(),
                lib.to_string_lossy().into_owned(),
            ]),
            ExitCode::FAILURE
        );

        assert_eq!(
            run(&[
                "library".into(),
                "status".into(),
                "--path".into(),
                lib.to_string_lossy().into_owned(),
            ]),
            ExitCode::SUCCESS
        );

        // Invalid fixture fails validation.
        let bad = fixture_path("invalid/bad_line_type.ldr");
        assert_eq!(
            run(&["validate".into(), bad.to_string_lossy().into_owned()]),
            ExitCode::FAILURE
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn convert_flatten_keeps_embedded_custom_part_blocks() {
        let dir = temp_dir("convert_custom");
        let input = dir.join("custom.mpd");
        let out = dir.join("out.mpd");
        fs::write(
            &input,
            "0 FILE main.ldr\n\
             1 4 0 0 0 1 0 0 0 1 0 0 0 1 bl_5850.dat\n\
             0 FILE bl_5850.dat\n\
             3 16 0 0 0 1 0 0 0 0 1\n\
             1 16 0 0 0 1 0 0 0 1 0 0 0 1 s/bl_5850s01.dat\n\
             0 FILE s/bl_5850s01.dat\n\
             3 16 0 0 0 2 0 0 0 0 2\n",
        )
        .unwrap();

        assert_eq!(
            run(&[
                "convert".into(),
                input.to_string_lossy().into_owned(),
                out.to_string_lossy().into_owned(),
                "--flatten".into(),
            ]),
            ExitCode::SUCCESS
        );
        let text = fs::read_to_string(&out).unwrap();
        assert!(text.contains("0 FILE bl_5850.dat"), "custom part block kept:\n{text}");
        assert!(
            text.contains("0 FILE s/bl_5850s01.dat"),
            "nested custom sub-file kept:\n{text}"
        );
        let model = open_model_bytes(text.as_bytes(), Some("out.mpd")).unwrap();
        assert_eq!(model.len(), 1);
        assert_eq!(model.placements()[0].part.as_str(), "bl_5850.dat");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_without_library_is_invalid() {
        let input = fixture_path("simple_model.ldr");
        let model = open_model_bytes(&fs::read(&input).unwrap(), Some("simple_model.ldr")).unwrap();
        assert_eq!(validate_with_library(&input, &model, None), ExitCode::FAILURE);
    }

    #[test]
    fn validate_reports_flatten_errors_as_problems() {
        let dir = temp_dir("flatten_err");
        let lib = dir.join("lib");
        fs::create_dir_all(lib.join("parts")).unwrap();
        // A part file that is indexed but cannot be parsed, so flattening fails.
        fs::write(
            lib.join("parts/3001.dat"),
            "0 Broken brick\n9 this is not a line type\n",
        )
        .unwrap();

        let input = fixture_path("simple_model.ldr");
        let model = open_model_bytes(&fs::read(&input).unwrap(), Some("simple_model.ldr")).unwrap();
        let source = LibrarySource::from_path(&lib).unwrap();
        assert_eq!(validate_with_library(&input, &model, Some(source)), ExitCode::FAILURE);

        let _ = fs::remove_dir_all(&dir);
    }
}
