//! Optional Rebrickable part-to-produced-colours catalog.
//!
//! LDraw's `complete.zip` contains geometry and the `LDConfig.ldr` palette, but not which colours
//! each part was manufactured in. This module fetches Rebrickable's public `colors.csv.gz` and
//! `elements.csv.gz` dumps on demand, maps Rebrickable colour IDs to LDraw [`ColorId`]s, and
//! caches a compact `part_colors.tsv` file in the user's QuickBrick data directory.

use crate::library::default_user_library_dir;
use flate2::read::GzDecoder;
use quickbrick_core::{ColorId, ColorTable};
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Rebrickable public gzipped colour table CSV.
pub const REBRICKABLE_COLORS_CSV_GZ_URL: &str = "https://cdn.rebrickable.com/media/downloads/colors.csv.gz";
/// Rebrickable public gzipped elements table CSV (`element_id,part_num,color_id,design_id`).
pub const REBRICKABLE_ELEMENTS_CSV_GZ_URL: &str = "https://cdn.rebrickable.com/media/downloads/elements.csv.gz";

const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_CSV_GZ_BYTES: u64 = 32 * 1024 * 1024;

/// Default per-user cache path for the compact `part_colors.tsv` catalog.
pub fn default_color_catalog_path() -> Option<PathBuf> {
    default_user_library_dir().map(|dir| dir.join("part_colors.tsv"))
}

/// Mapping from lowercase part numbers to sorted, deduplicated produced LDraw [`ColorId`]s.
#[derive(Debug, Clone, Default)]
pub struct PartColorCatalog {
    parts: HashMap<String, Vec<ColorId>>,
}

impl PartColorCatalog {
    pub fn len(&self) -> usize {
        self.parts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    /// Look up the produced LDraw colours for `part_id` (e.g. `"3001.dat"`), checking any
    /// `Rebrickable <id>` keyword from the LDraw header first, then the filename stem.
    pub fn colors_for_part(&self, part_id: &str, keywords: &[String]) -> Option<&[ColorId]> {
        for kw in keywords {
            if let Some(rb_id) = strip_prefix_ignore_ascii_case(kw.trim(), "rebrickable ") {
                let key = rb_id.trim().to_ascii_lowercase();
                if let Some(cols) = self.parts.get(&key) {
                    return Some(cols.as_slice());
                }
            }
        }
        let lower = part_id.to_ascii_lowercase();
        let stem = lower
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&lower)
            .strip_suffix(".dat")
            .unwrap_or(&lower);
        self.parts.get(stem).map(Vec::as_slice)
    }

    /// Parse Rebrickable `colors.csv` and `elements.csv` bytes and map colour IDs into `ldraw_colors`.
    pub fn parse_rebrickable_csv(colors_csv: &[u8], elements_csv: &[u8], ldraw_colors: &ColorTable) -> Self {
        let rb_to_ldraw = build_color_id_map(colors_csv, ldraw_colors);
        let text = String::from_utf8_lossy(elements_csv);
        let mut parts: HashMap<String, Vec<ColorId>> = HashMap::new();

        for (line_idx, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line_idx == 0 {
                continue;
            }
            let fields = split_csv_row(line);
            if fields.len() < 3 {
                continue;
            }
            let part_num = fields[1].trim().to_ascii_lowercase();
            let Ok(rb_color) = fields[2].trim().parse::<i32>() else {
                continue;
            };
            if part_num.is_empty() {
                continue;
            }
            if let Some(&ldraw_id) = rb_to_ldraw.get(&rb_color) {
                parts.entry(part_num).or_default().push(ldraw_id);
            }
        }

        for cols in parts.values_mut() {
            cols.sort_by_key(|c| c.0);
            cols.dedup();
        }
        Self { parts }
    }

    /// Atomically write the catalog as a compact `part_num\tcode,code,...` TSV file.
    pub fn save_tsv(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut keys: Vec<&String> = self.parts.keys().collect();
        keys.sort();
        let mut buf = String::with_capacity(self.parts.len() * 24);
        for key in keys {
            if let Some(cols) = self.parts.get(key)
                && !cols.is_empty()
            {
                buf.push_str(key);
                buf.push('\t');
                for (i, c) in cols.iter().enumerate() {
                    if i > 0 {
                        buf.push(',');
                    }
                    buf.push_str(&c.0.to_string());
                }
                buf.push('\n');
            }
        }
        let tmp = path.with_extension("tsv.tmp");
        fs::write(&tmp, buf.as_bytes())?;
        fs::rename(&tmp, path)?;
        Ok(())
    }

    /// Load a previously saved `part_colors.tsv` cache from `path`.
    pub fn load_tsv(path: &Path) -> io::Result<Self> {
        let text = fs::read_to_string(path)?;
        let mut parts: HashMap<String, Vec<ColorId>> = HashMap::new();
        for line in text.lines() {
            let Some((part, rest)) = line.split_once('\t') else {
                continue;
            };
            let cols: Vec<ColorId> = rest
                .split(',')
                .filter_map(|s| s.trim().parse::<u32>().ok().map(ColorId))
                .collect();
            if !part.is_empty() && !cols.is_empty() {
                parts.insert(part.to_owned(), cols);
            }
        }
        Ok(Self { parts })
    }
}

/// Download Rebrickable's `colors.csv.gz` and `elements.csv.gz`, map them to `ldraw_colors`,
/// save the compact TSV cache at `dest`, and return the loaded catalog.
pub fn download_rebrickable_catalog(dest: &Path, ldraw_colors: &ColorTable) -> Result<PartColorCatalog, String> {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(DOWNLOAD_TIMEOUT))
        .build();
    let agent = ureq::Agent::new_with_config(config);

    let colors_csv = fetch_and_gunzip(&agent, REBRICKABLE_COLORS_CSV_GZ_URL)?;
    let elements_csv = fetch_and_gunzip(&agent, REBRICKABLE_ELEMENTS_CSV_GZ_URL)?;

    let catalog = PartColorCatalog::parse_rebrickable_csv(&colors_csv, &elements_csv, ldraw_colors);
    if catalog.is_empty() {
        return Err("Rebrickable catalog contained no mapped part colours".to_owned());
    }
    catalog
        .save_tsv(dest)
        .map_err(|e| format!("failed to write {}: {e}", dest.display()))?;
    Ok(catalog)
}

fn fetch_and_gunzip(agent: &ureq::Agent, url: &str) -> Result<Vec<u8>, String> {
    let resp = agent
        .get(url)
        .header("User-Agent", "QuickBrick/0.0.1")
        .call()
        .map_err(|e| format!("GET {url} failed: {e}"))?;
    let mut reader = resp.into_body().into_reader().take(MAX_CSV_GZ_BYTES);
    let mut gz_bytes = Vec::new();
    reader
        .read_to_end(&mut gz_bytes)
        .map_err(|e| format!("reading {url} failed: {e}"))?;

    let mut decoder = GzDecoder::new(gz_bytes.as_slice());
    let mut out = Vec::new();
    decoder
        .read_to_end(&mut out)
        .map_err(|e| format!("decompressing {url} failed: {e}"))?;
    Ok(out)
}

fn build_color_id_map(colors_csv: &[u8], ldraw_colors: &ColorTable) -> HashMap<i32, ColorId> {
    // Index LDConfig colours by (rgb, is_trans) for fallback matching when Rebrickable IDs differ.
    let mut by_rgb_trans: HashMap<([u8; 3], bool), ColorId> = HashMap::new();
    for (&code, def) in ldraw_colors.iter() {
        let is_trans = def.alpha < 255;
        by_rgb_trans.entry((def.rgb, is_trans)).or_insert(code);
    }

    let text = String::from_utf8_lossy(colors_csv);
    let mut map = HashMap::new();
    for (line_idx, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line_idx == 0 {
            continue;
        }
        let fields = split_csv_row(line);
        if fields.len() < 4 {
            continue;
        }
        let Ok(rb_id) = fields[0].trim().parse::<i32>() else {
            continue;
        };
        let is_trans = fields[3].trim().eq_ignore_ascii_case("true") || fields[3].trim().eq_ignore_ascii_case("t");

        // 1. Direct LDraw code match when transparency agrees (Rebrickable IDs mirror LDraw for
        //    most standard LEGO colours).
        if let Ok(code) = u32::try_from(rb_id)
            && let Some(entry) = ldraw_colors.get(ColorId(code))
            && (entry.alpha < 255) == is_trans
        {
            map.insert(rb_id, entry.code);
            continue;
        }

        // 2. Fallback: exact (RGB, is_trans) match against LDConfig.ldr.
        if let Some(rgb) = parse_hex_rgb(fields[2].trim())
            && let Some(&ldraw_id) = by_rgb_trans.get(&(rgb, is_trans))
        {
            map.insert(rb_id, ldraw_id);
        }
    }
    map
}

fn parse_hex_rgb(hex: &str) -> Option<[u8; 3]> {
    let hex = hex.strip_prefix('#').unwrap_or(hex);
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some([r, g, b])
}

/// Minimal RFC-4180 CSV row splitter supporting double-quoted fields containing commas.
fn split_csv_row(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let mut start = 0;
    let mut in_quotes = false;
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'"' => in_quotes = !in_quotes,
            b',' if !in_quotes => {
                out.push(line[start..i].trim_matches('"'));
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(line[start..].trim_matches('"'));
    out
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() < prefix.len() || !s.is_char_boundary(prefix.len()) {
        return None;
    }
    let (head, tail) = s.split_at(prefix.len());
    head.eq_ignore_ascii_case(prefix).then_some(tail)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use crate::color::parse_ldconfig_str;

    const MINI_LDCONFIG: &str = "\
0 !COLOUR Black CODE 0 VALUE #05131D EDGE #595959
0 !COLOUR Red CODE 4 VALUE #C91A09 EDGE #333333
0 !COLOUR Trans_Clear CODE 47 VALUE #FCFCFC EDGE #FFFFFF ALPHA 128
0 !COLOUR Bright_Pink CODE 29 VALUE #E4ADC8 EDGE #333333
";

    const MINI_COLORS_CSV: &str = "\
id,name,rgb,is_trans
0,Black,05131D,False
4,Red,C91A09,False
47,\"Trans-Clear, Classic\",FCFCFC,True
222,Bright Pink (RB alias),E4ADC8,False
";

    const MINI_ELEMENTS_CSV: &str = "\
element_id,part_num,color_id,design_id
300126,3001,0,3001
300121,3001,4,3001
300121dup,3001,4,3001
6000001,3001,222,3001
6100001,18394pat0002,47,18394
";

    #[test]
    fn parses_rebrickable_csv_maps_direct_and_rgb_and_round_trips_tsv() {
        let table = parse_ldconfig_str(MINI_LDCONFIG).unwrap();
        let cat =
            PartColorCatalog::parse_rebrickable_csv(MINI_COLORS_CSV.as_bytes(), MINI_ELEMENTS_CSV.as_bytes(), &table);

        // 3001 has Black(0), Red(4, deduped), and Bright Pink mapped via RGB from RB 222 -> LDraw 29.
        let brick_cols = cat.colors_for_part("3001.dat", &[]).unwrap();
        assert_eq!(brick_cols, &[ColorId(0), ColorId(4), ColorId(29)]);

        // Rebrickable keyword maps 18394p02.dat -> 18394pat0002 -> Trans_Clear(47).
        let kws = vec!["Bricklink 18394pb02".to_owned(), "Rebrickable 18394pat0002".to_owned()];
        let flame_cols = cat.colors_for_part("18394p02.dat", &kws).unwrap();
        assert_eq!(flame_cols, &[ColorId(47)]);

        // TSV round-trip.
        let path = std::env::temp_dir().join(format!("quickbrick-cat-{}.tsv", std::process::id()));
        cat.save_tsv(&path).unwrap();
        let loaded = PartColorCatalog::load_tsv(&path).unwrap();
        assert_eq!(loaded.colors_for_part("3001.dat", &[]).unwrap(), brick_cols);
        assert_eq!(loaded.colors_for_part("18394p02.dat", &kws).unwrap(), flame_cols);
        let _ = fs::remove_file(&path);
    }
}
