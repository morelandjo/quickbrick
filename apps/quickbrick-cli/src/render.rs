//! `quickbrick-cli render`: headless offline photoreal path-traced PNG renderer (M11).

use quickbrick_core::{ColorId, ColorTable, Model, Vec3};
use quickbrick_ldraw::{
    CustomParts, LibrarySource, ModelFormat, OverlayResolver, PartIndex, StudDetail, collect_custom_parts,
    flatten_part_with_lod, locate_library, normalise_part_key, open_any_model_bytes,
};
use quickbrick_render::{
    BackgroundMode, Camera, CameraPreset, PtConfig, PtEnvMap, PtLighting, PtMaterial, PtMeshInput, PtPlacementInput,
    PtScene, RenderBackend, StudioPreset, render_to_png,
};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

const RENDER_USAGE: &str = "\
USAGE:
    quickbrick-cli render <INPUT> <OUTPUT.png> [OPTIONS]

OPTIONS:
    --width <PX>            Image width in pixels (default: 1280)
    --height <PX>           Image height in pixels (default: 720)
    --samples <N>           Samples per pixel (default: 64)
    --bounces <N>           Max path bounces (default: 5)
    --backend <MODE>        auto | gpu | igpu | cpu (default: auto)
    --studio <PRESET>       light | dark | warm | three_point | daylight (default: light)
    --background <MODE>     cyclorama | solid | environment (default: cyclorama)
    --bg-color <HEX>        Background sRGB hex colour, e.g. #E1E4E9 or #1E242E
    --exposure <EV>         Exposure compensation in EV, e.g. -0.5 or 0.5 (default: 0.0)
    --key-strength <F>      Key light multiplier (default: 1.0)
    --light-angle <DEG>     Key light horizontal azimuth in degrees (default: 38)
    --light-height <DEG>    Key light elevation in degrees (default: 50)
    --shadow-softness <F>   Key light angular softness 0.0..0.5 (default: 0.08)
    --ambient <F>           Studio environment / fill multiplier (default: 0.85)
    --brick-seams <F>       Brick micro-bevel & seam darkening 0.0..1.0 (default: 0.45)
    --hdri <PATH>           Equirectangular environment map (.hdr, .exr, .png, .jpg; max 512 MiB)
    --hdri-rotation <DEG>   Horizontal rotation of the loaded HDRI in degrees (default: 0)
    --no-floor              Disable the studio floor plane
    --library <PATH>        Path to an LDraw library directory or complete.zip
";

struct RenderCliArgs {
    input: PathBuf,
    output: PathBuf,
    width: u32,
    height: u32,
    samples: u32,
    max_bounces: u32,
    backend: RenderBackend,
    studio: StudioPreset,
    background: BackgroundMode,
    background_color: [u8; 3],
    floor: bool,
    lighting: PtLighting,
    hdri: Option<PathBuf>,
    library: Option<PathBuf>,
}

pub(crate) fn run_render(args: &[String]) -> ExitCode {
    let parsed = match parse_args(args) {
        Ok(Some(p)) => p,
        Ok(None) => {
            print!("{RENDER_USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(msg) => {
            eprintln!("quickbrick-cli render: {msg}\n\n{RENDER_USAGE}");
            return ExitCode::from(2);
        }
    };

    let bytes = match fs::read(&parsed.input) {
        Ok(b) => b,
        Err(err) => {
            eprintln!(
                "quickbrick-cli render: failed to read {}: {err}",
                parsed.input.display()
            );
            return ExitCode::FAILURE;
        }
    };
    let input_name = parsed.input.file_name().and_then(|s| s.to_str());
    let (model, format) = match open_any_model_bytes(&bytes, input_name) {
        Ok(m) => m,
        Err(err) => {
            eprintln!(
                "quickbrick-cli render: failed to parse {}: {err}",
                parsed.input.display()
            );
            return ExitCode::FAILURE;
        }
    };

    let lib_source = match &parsed.library {
        Some(p) => match LibrarySource::from_path(p) {
            Ok(src) => Some(src),
            Err(err) => {
                eprintln!("quickbrick-cli render: {err}");
                return ExitCode::FAILURE;
            }
        },
        None => locate_library(None),
    };
    let Some(source) = lib_source else {
        eprintln!(
            "quickbrick-cli render: no LDraw library found; pass --library PATH, set LDRAWDIR, \
             or run `quickbrick-cli library fetch`"
        );
        return ExitCode::FAILURE;
    };

    let t_load = Instant::now();
    let index = match PartIndex::build(source) {
        Ok(index) => index,
        Err(err) => {
            eprintln!("quickbrick-cli render: failed to index library: {err}");
            return ExitCode::FAILURE;
        }
    };
    let custom_parts: CustomParts = if matches!(format, ModelFormat::StudioIo | ModelFormat::Mpd | ModelFormat::Ldr) {
        collect_custom_parts(&bytes, format, &model, |key| index.get(key).is_some())
    } else {
        CustomParts::new()
    };
    let resolver = OverlayResolver {
        overlay: &custom_parts,
        base: &index,
    };
    let colors = index.load_color_table().unwrap_or_default();

    let (meshes, placements, materials, missing_parts) = build_scene_inputs(&model, &resolver, &colors);
    let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;

    if placements.is_empty() {
        eprintln!("quickbrick-cli render: model has no renderable geometry");
        return ExitCode::FAILURE;
    }

    let env_map = match &parsed.hdri {
        Some(path) => match PtEnvMap::load_hdr_file(path) {
            Ok(env) => Some(Arc::new(env)),
            Err(err) => {
                eprintln!("quickbrick-cli render: failed to load HDRI {}: {err}", path.display());
                return ExitCode::FAILURE;
            }
        },
        None => None,
    };
    let scene = PtScene::build(&meshes, materials, &placements).with_env_map(env_map);
    let aspect = (parsed.width.max(1) as f32) / (parsed.height.max(1) as f32);
    let mut camera = Camera::default();
    let floor_y = if let Some((min, max)) = scene.bounds {
        camera.set_preset(CameraPreset::Isometric);
        camera.fit_to_bounds(min, max, aspect);
        max.y
    } else {
        24.0
    };

    let config = PtConfig {
        width: parsed.width,
        height: parsed.height,
        samples: parsed.samples,
        max_bounces: parsed.max_bounces,
        studio: parsed.studio,
        background: parsed.background,
        background_color: parsed.background_color,
        floor_color: parsed.background_color,
        show_floor: parsed.floor,
        floor_y,
        backend: parsed.backend,
        lighting: parsed.lighting,
        point_lights: Vec::new(),
    };

    let (png_bytes, stats) = match render_to_png(&scene, &camera, config) {
        Ok(res) => res,
        Err(err) => {
            eprintln!("quickbrick-cli render: {err}");
            return ExitCode::FAILURE;
        }
    };

    if let Some(parent) = parsed.output.parent()
        && !parent.as_os_str().is_empty()
        && let Err(err) = fs::create_dir_all(parent)
    {
        eprintln!(
            "quickbrick-cli render: failed to create output directory {}: {err}",
            parent.display()
        );
        return ExitCode::FAILURE;
    }
    if let Err(err) = fs::write(&parsed.output, &png_bytes) {
        eprintln!(
            "quickbrick-cli render: failed to write {}: {err}",
            parsed.output.display()
        );
        return ExitCode::FAILURE;
    }

    let render_secs = stats.render_time.as_secs_f64();
    let spp_per_sec = if render_secs > 0.0 {
        f64::from(stats.samples) / render_secs
    } else {
        0.0
    };
    let adapter = stats.adapter_name.as_deref().unwrap_or("multi-core CPU");

    println!(
        "Rendered {} ({}x{}, {} spp) via {} [{}]",
        parsed.output.display(),
        stats.width,
        stats.height,
        stats.samples,
        stats.backend_used,
        adapter,
    );
    println!(
        "  scene: {} instances, {} unique meshes, {} triangles ({} missing parts)",
        stats.instances,
        meshes.len(),
        stats.unique_triangles,
        missing_parts,
    );
    println!(
        "  timings: load+flatten {:.1} ms | BVH {:.1} ms | trace {:.1} ms ({:.2} spp/s)",
        load_ms,
        stats.bvh_build_time.as_secs_f64() * 1000.0,
        render_secs * 1000.0,
        spp_per_sec,
    );
    if stats.tiles > 1 {
        println!("  tiles: {} (rendered one after another)", stats.tiles);
    }
    if let Some(reason) = &stats.fallback_reason {
        eprintln!("  note: {reason}");
    }

    ExitCode::SUCCESS
}

fn build_scene_inputs(
    model: &Model,
    resolver: &OverlayResolver<'_, PartIndex>,
    colors: &ColorTable,
) -> (Vec<PtMeshInput>, Vec<PtPlacementInput>, Vec<PtMaterial>, usize) {
    // Part key -> list of (sub_color, mesh_index). `ColorId::MAIN` inherits the placement's colour.
    let mut part_buckets: HashMap<String, Vec<(ColorId, usize)>> = HashMap::new();
    let mut meshes: Vec<PtMeshInput> = Vec::new();
    let mut missing_parts = 0usize;

    // ColourId -> material index in `materials`.
    let mut material_map: HashMap<ColorId, usize> = HashMap::new();
    let mut materials: Vec<PtMaterial> = Vec::new();
    let mut intern_material = |color: ColorId| -> usize {
        if let Some(&id) = material_map.get(&color) {
            return id;
        }
        let mat = match colors.resolve(color, ColorId::MAIN) {
            Some(resolved) => PtMaterial::from_resolved(&resolved),
            None => PtMaterial::from_rgba_and_finish([0.7, 0.7, 0.7, 1.0], None, 0),
        };
        let id = materials.len();
        materials.push(mat);
        material_map.insert(color, id);
        id
    };

    let mut placements: Vec<PtPlacementInput> = Vec::new();

    for (source, placement) in model.placements().iter().enumerate() {
        let key = normalise_part_key(placement.part.as_str());
        if !part_buckets.contains_key(&key) {
            let mut buckets_for_part = Vec::new();
            match flatten_part_with_lod(placement.part.as_str(), ColorId::MAIN, resolver, StudDetail::Full) {
                Ok(flat) => {
                    let mut by_color: BTreeMap<ColorId, Vec<([Vec3; 3], Vec3)>> = BTreeMap::new();
                    for tri in &flat.triangles {
                        by_color.entry(tri.color).or_default().push((tri.vertices, tri.normal));
                    }
                    for (tri_color, tris) in by_color {
                        if tris.is_empty() {
                            continue;
                        }
                        let mesh_idx = meshes.len();
                        meshes.push(PtMeshInput { triangles: tris });
                        buckets_for_part.push((tri_color, mesh_idx));
                    }
                }
                Err(_) => {
                    missing_parts += 1;
                }
            }
            part_buckets.insert(key.clone(), buckets_for_part);
        }

        if let Some(buckets) = part_buckets.get(&key) {
            for &(tri_color, mesh_index) in buckets {
                let resolved_color = if tri_color == ColorId::MAIN {
                    placement.color
                } else {
                    tri_color
                };
                let material_index = intern_material(resolved_color);
                placements.push(PtPlacementInput {
                    mesh_index,
                    material_index,
                    transform: placement.transform,
                    step: placement.step,
                    source,
                });
            }
        }
    }

    (meshes, placements, materials, missing_parts)
}

fn parse_args(args: &[String]) -> Result<Option<RenderCliArgs>, String> {
    let mut positional: Vec<&str> = Vec::new();
    let mut width = 1280u32;
    let mut height = 720u32;
    let mut samples = 64u32;
    let mut max_bounces = 5u32;
    let mut backend = RenderBackend::Auto;
    let mut studio = StudioPreset::StudioLight;
    let mut background = BackgroundMode::Cyclorama;
    let mut background_color: Option<[u8; 3]> = None;
    let mut floor = true;
    let mut lighting = PtLighting::default();
    let mut hdri: Option<PathBuf> = None;
    let mut library: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "help" | "--help" | "-h" => return Ok(None),
            "--width" => {
                i += 1;
                width = parse_u32_flag(args.get(i), "--width")?;
            }
            "--height" => {
                i += 1;
                height = parse_u32_flag(args.get(i), "--height")?;
            }
            "--samples" => {
                i += 1;
                samples = parse_u32_flag(args.get(i), "--samples")?;
            }
            "--bounces" => {
                i += 1;
                max_bounces = parse_u32_flag(args.get(i), "--bounces")?;
            }
            "--backend" => {
                i += 1;
                let val = args.get(i).ok_or("--backend requires a value (auto|gpu|igpu|cpu)")?;
                backend = match val.as_str() {
                    "auto" => RenderBackend::Auto,
                    "gpu" | "dgpu" => RenderBackend::Gpu,
                    "igpu" | "internal" | "integrated" => RenderBackend::GpuLowPower,
                    "cpu" => RenderBackend::Cpu,
                    other => return Err(format!("unknown --backend '{other}' (expected auto|gpu|igpu|cpu)")),
                };
            }
            "--studio" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or("--studio requires a value (light|dark|warm|three_point|daylight)")?;
                studio = match val.as_str() {
                    "light" => StudioPreset::StudioLight,
                    "dark" => StudioPreset::StudioDark,
                    "warm" => StudioPreset::StudioWarm,
                    "three_point" | "three-point" | "3point" => StudioPreset::ThreePoint,
                    "daylight" | "outdoor" => StudioPreset::OutdoorDaylight,
                    other => {
                        return Err(format!(
                            "unknown --studio '{other}' (expected light|dark|warm|three_point|daylight)"
                        ));
                    }
                };
            }
            "--background" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or("--background requires a value (cyclorama|solid|environment)")?;
                background = match val.as_str() {
                    "cyclorama" | "studio" => BackgroundMode::Cyclorama,
                    "solid" | "static" => BackgroundMode::SolidColor,
                    "environment" | "env" | "hdri" => BackgroundMode::Environment,
                    other => {
                        return Err(format!(
                            "unknown --background '{other}' (expected cyclorama|solid|environment)"
                        ));
                    }
                };
            }
            "--bg-color" => {
                i += 1;
                let val = args.get(i).ok_or("--bg-color requires a hex colour like #E1E4E9")?;
                background_color = Some(parse_hex_rgb(val)?);
            }
            "--exposure" => {
                i += 1;
                lighting.exposure_ev = parse_f32_flag(args.get(i), "--exposure")?;
            }
            "--key-strength" => {
                i += 1;
                lighting.key_intensity = parse_f32_flag(args.get(i), "--key-strength")?;
            }
            "--light-angle" => {
                i += 1;
                lighting.key_azimuth_deg = parse_f32_flag(args.get(i), "--light-angle")?;
            }
            "--light-height" => {
                i += 1;
                lighting.key_elevation_deg = parse_f32_flag(args.get(i), "--light-height")?;
            }
            "--shadow-softness" => {
                i += 1;
                lighting.shadow_softness = parse_f32_flag(args.get(i), "--shadow-softness")?;
            }
            "--ambient" => {
                i += 1;
                lighting.env_intensity = parse_f32_flag(args.get(i), "--ambient")?;
            }
            "--brick-seams" => {
                i += 1;
                lighting.brick_seams = parse_f32_flag(args.get(i), "--brick-seams")?;
            }
            "--hdri" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or("--hdri requires a path to an environment map (.hdr, .exr, .png, .jpg)")?;
                hdri = Some(PathBuf::from(val));
            }
            "--hdri-rotation" => {
                i += 1;
                lighting.hdri_rotation_deg = parse_f32_flag(args.get(i), "--hdri-rotation")?;
            }
            "--no-floor" => floor = false,
            "--library" => {
                i += 1;
                let val = args.get(i).ok_or("--library requires a path")?;
                library = Some(PathBuf::from(val));
            }
            s if s.starts_with('-') => return Err(format!("unknown option '{s}'")),
            s => positional.push(s),
        }
        i += 1;
    }

    if positional.len() != 2 {
        return Err("expected <INPUT> and <OUTPUT.png>".to_owned());
    }

    Ok(Some(RenderCliArgs {
        input: PathBuf::from(positional[0]),
        output: PathBuf::from(positional[1]),
        width: width.max(1),
        height: height.max(1),
        samples: samples.max(1),
        max_bounces: max_bounces.clamp(1, 12),
        backend,
        studio,
        background,
        background_color: background_color.unwrap_or_else(|| studio.default_background_color()),
        floor,
        lighting,
        hdri,
        library,
    }))
}

fn parse_u32_flag(val: Option<&String>, flag: &str) -> Result<u32, String> {
    let s = val.ok_or_else(|| format!("{flag} requires an integer value"))?;
    s.parse::<u32>()
        .map_err(|_| format!("{flag}: invalid positive integer '{s}'"))
}

fn parse_f32_flag(val: Option<&String>, flag: &str) -> Result<f32, String> {
    let s = val.ok_or_else(|| format!("{flag} requires a numeric value"))?;
    s.parse::<f32>().map_err(|_| format!("{flag}: invalid number '{s}'"))
}

fn parse_hex_rgb(val: &str) -> Result<[u8; 3], String> {
    let hex = val.trim().strip_prefix('#').unwrap_or(val.trim());
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "--bg-color: expected 6 ASCII hex digits like #E1E4E9, got '{val}'"
        ));
    }
    let r = u8::from_str_radix(&hex[0..2], 16).map_err(|_| format!("--bg-color: invalid hex '{val}'"))?;
    let g = u8::from_str_radix(&hex[2..4], 16).map_err(|_| format!("--bg-color: invalid hex '{val}'"))?;
    let b = u8::from_str_radix(&hex[4..6], 16).map_err(|_| format!("--bg-color: invalid hex '{val}'"))?;
    Ok([r, g, b])
}

#[cfg(test)]
mod hex_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::parse_hex_rgb;

    #[test]
    fn valid_hex() {
        assert_eq!(parse_hex_rgb("#E1E4E9").unwrap(), [0xE1, 0xE4, 0xE9]);
        assert_eq!(parse_hex_rgb("00ff10").unwrap(), [0, 255, 16]);
    }

    #[test]
    fn non_ascii_is_error() {
        assert!(parse_hex_rgb("#ééé").is_err());
    }

    #[test]
    fn wrong_length_or_digits_is_error() {
        assert!(parse_hex_rgb("#fff").is_err());
        assert!(parse_hex_rgb("#1234567").is_err());
        assert!(parse_hex_rgb("#gggggg").is_err());
    }
}
