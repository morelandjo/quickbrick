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
/// Cap on decompressed CSV size. `elements.csv` was about 2.9 MB in December 2026.
const MAX_CSV_BYTES: u64 = 64 * 1024 * 1024;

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
        .header("User-Agent", concat!("QuickBrick/", env!("CARGO_PKG_VERSION")))
        .call()
        .map_err(|e| format!("GET {url} failed: {e}"))?;
    let mut reader = resp.into_body().into_reader().take(MAX_CSV_GZ_BYTES);
    let mut gz_bytes = Vec::new();
    reader
        .read_to_end(&mut gz_bytes)
        .map_err(|e| format!("reading {url} failed: {e}"))?;
    gunzip_capped(&gz_bytes, MAX_CSV_BYTES).map_err(|e| format!("decompressing {url} failed: {e}"))
}

/// Gunzip `gz_bytes`, refusing output larger than `max_out` bytes (guards against gzip bombs).
fn gunzip_capped(gz_bytes: &[u8], max_out: u64) -> Result<Vec<u8>, String> {
    let mut decoder = GzDecoder::new(gz_bytes).take(max_out.saturating_add(1));
    let mut out = Vec::new();
    decoder.read_to_end(&mut out).map_err(|e| e.to_string())?;
    if out.len() as u64 > max_out {
        return Err(format!("decompressed data exceeds {max_out} bytes"));
    }
    Ok(out)
}

/// Rebrickable colours whose names differ from LDraw's but which are the same colour.
///
/// Rebrickable names mostly follow BrickLink and LDraw names follow LEGO, so a few colours do not
/// match by name. Each entry is `(rebrickable id, rebrickable name, LDraw code, LDraw name)` and
/// applies only when both names still match, so a renumbering on either side skips the colour
/// instead of mis-mapping it. Entries were hand-checked against `colors.csv` and `LDConfig.ldr`
/// (December 2026): the silver and titanium entries have identical RGB on both sides; the other
/// two share the same number on both sides, with near RGB and an abbreviated or BrickLink-style
/// name.
const NAME_ALIASES: &[(i32, &str, u32, &str)] = &[
    (76, "Speckle DBGray-Silver", 76, "Speckle_Dark_Bluish_Grey_Silver"),
    (85, "Dark Purple", 85, "Medium_Lilac"),
    (179, "Flat Silver", 179, "Pearl_Silver"),
    (1103, "Pearl Titanium", 316, "Titanium_Metallic"),
];

/// Normalise a colour name for comparison: ASCII lowercase, `gray` spelled `grey`, and only
/// letters and digits kept (so `Light Bluish Gray` and `Light_Bluish_Grey` compare equal).
fn normalize_color_name(name: &str) -> String {
    name.to_ascii_lowercase()
        .replace("gray", "grey")
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect()
}

/// Build the Rebrickable colour ID to LDraw [`ColorId`] map.
///
/// Rebrickable IDs are not a reliable copy of LDraw codes. Measured against the current
/// `LDConfig.ldr`, several shared numbers name different colours (for example Rebrickable 41
/// `Trans-Light Blue` is LDraw 43, while LDraw 41 is `Trans_Medium_Blue`), and RGB values differ
/// widely because LDraw revised its palette, so RGB cannot confirm or find a match either. A
/// colour is therefore mapped only when its normalised name, with matching transparency, equals
/// an LDraw colour name, or through [`NAME_ALIASES`]. Anything else is skipped, never guessed.
fn build_color_id_map(colors_csv: &[u8], ldraw_colors: &ColorTable) -> HashMap<i32, ColorId> {
    let mut by_name: HashMap<(String, bool), ColorId> = HashMap::new();
    for (&code, def) in ldraw_colors.iter() {
        by_name
            .entry((normalize_color_name(&def.name), def.alpha < 255))
            .or_insert(code);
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
        let name = fields[1].trim();
        let is_trans = fields[3].trim().eq_ignore_ascii_case("true") || fields[3].trim().eq_ignore_ascii_case("t");
        if let Some(code) = map_rebrickable_color(rb_id, name, is_trans, &by_name, ldraw_colors) {
            map.insert(rb_id, code);
        }
    }
    map
}

/// Map one Rebrickable colour to LDraw: by normalised name first, then by [`NAME_ALIASES`].
fn map_rebrickable_color(
    rb_id: i32,
    rb_name: &str,
    is_trans: bool,
    by_name: &HashMap<(String, bool), ColorId>,
    ldraw_colors: &ColorTable,
) -> Option<ColorId> {
    let norm = normalize_color_name(rb_name);
    if let Some(&code) = by_name.get(&(norm.clone(), is_trans)) {
        return Some(code);
    }
    let &(_, _, code, ld_name) = NAME_ALIASES
        .iter()
        .find(|(id, name, _, _)| *id == rb_id && normalize_color_name(name) == norm)?;
    ldraw_colors
        .get(ColorId(code))
        .filter(|def| (def.alpha < 255) == is_trans && normalize_color_name(&def.name) == normalize_color_name(ld_name))
        .map(|def| def.code)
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
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write;

    // Hand-written fixtures. Names follow the real files' conventions (LDraw uses underscores and
    // LEGO names; Rebrickable uses BrickLink-style names) but the rows are a small subset.
    const MINI_LDCONFIG: &str = "\
0 !COLOUR Black CODE 0 VALUE #05131D EDGE #595959
0 !COLOUR Red CODE 4 VALUE #C91A09 EDGE #333333
0 !COLOUR Bright_Pink CODE 29 VALUE #E4ADC8 EDGE #333333
0 !COLOUR Trans_Medium_Blue CODE 41 VALUE #559AB7 EDGE #333333 ALPHA 128
0 !COLOUR Trans_Light_Blue CODE 43 VALUE #AEE9EF EDGE #333333 ALPHA 128
0 !COLOUR Trans_Clear CODE 47 VALUE #FCFCFC EDGE #FFFFFF ALPHA 128
0 !COLOUR Light_Bluish_Grey CODE 71 VALUE #969696 EDGE #333333
0 !COLOUR Medium_Lilac CODE 85 VALUE #441A91 EDGE #333333
0 !COLOUR Yellowish_Green CODE 326 VALUE #E2F99A EDGE #333333
";

    const MINI_COLORS_CSV: &str = "\
id,name,rgb,is_trans,num_parts,num_sets,y1,y2
0,Black,05131D,False,1,1,1957,2027
4,Red,C91A09,False,1,1,1949,2027
41,Trans-Light Blue,AEEFEC,True,1,1,1960,2027
47,\"Trans-Clear\",FCFCFC,True,1,1,1960,2027
71,Light Bluish Gray,A0A5A9,False,1,1,2003,2027
85,Dark Purple,3F3691,False,1,1,2001,2027
326,Olive Green,9B9A5A,False,1,1,2002,2027
1062,Vibrant Yellow,E4ADC8,False,1,1,2020,2027
9999,[No Color/Any Color],05131D,False,1,1,1900,2027
";

    const MINI_ELEMENTS_CSV: &str = "\
element_id,part_num,color_id,design_id
300126,3001,0,3001
300121,3001,4,3001
300121dup,3001,4,3001
6000001,3001,41,3001
6000002,3001,71,3001
6000003,3001,85,3001
6000004,3001,326,3001
6000005,3001,1062,3001
6000006,3001,9999,3001
6100001,18394pat0002,47,18394
";

    fn mini_map() -> HashMap<i32, ColorId> {
        let table = parse_ldconfig_str(MINI_LDCONFIG).unwrap();
        build_color_id_map(MINI_COLORS_CSV.as_bytes(), &table)
    }

    #[test]
    fn matching_id_and_name_maps_to_same_code() {
        let map = mini_map();
        assert_eq!(map.get(&0), Some(&ColorId(0)));
        assert_eq!(map.get(&4), Some(&ColorId(4)));
        // Gray/Grey spelling and punctuation differences still match.
        assert_eq!(map.get(&71), Some(&ColorId(71)));
        assert_eq!(map.get(&47), Some(&ColorId(47)));
    }

    #[test]
    fn mismatching_id_maps_by_name_not_by_number() {
        // Rebrickable 41 is Trans-Light Blue; LDraw 41 is Trans_Medium_Blue and LDraw 43 is
        // Trans_Light_Blue. The direct-ID mapping would have picked 41.
        assert_eq!(mini_map().get(&41), Some(&ColorId(43)));
    }

    #[test]
    fn unmapped_colours_are_skipped_not_guessed() {
        let map = mini_map();
        // LDraw 326 exists but is a different colour, and there is no Olive_Green in the table.
        assert_eq!(map.get(&326), None);
        // RGB equals Bright_Pink exactly, but the name matches nothing: no RGB guessing.
        assert_eq!(map.get(&1062), None);
        // Placeholder colour shares Black's RGB.
        assert_eq!(map.get(&9999), None);
    }

    #[test]
    fn alias_applies_only_while_both_names_match() {
        assert_eq!(mini_map().get(&85), Some(&ColorId(85)));

        // LDraw side renumbered or renamed: alias must not fire.
        let renamed = MINI_LDCONFIG.replace("Medium_Lilac", "Some_Other_Colour");
        let table = parse_ldconfig_str(&renamed).unwrap();
        assert_eq!(build_color_id_map(MINI_COLORS_CSV.as_bytes(), &table).get(&85), None);

        // Rebrickable side reused the ID for another colour: alias must not fire.
        let table = parse_ldconfig_str(MINI_LDCONFIG).unwrap();
        let csv = "id,name,rgb,is_trans\n85,Something Else,3F3691,False\n";
        assert_eq!(build_color_id_map(csv.as_bytes(), &table).get(&85), None);
    }

    #[test]
    fn parses_rebrickable_csv_and_round_trips_tsv() {
        let table = parse_ldconfig_str(MINI_LDCONFIG).unwrap();
        let cat =
            PartColorCatalog::parse_rebrickable_csv(MINI_COLORS_CSV.as_bytes(), MINI_ELEMENTS_CSV.as_bytes(), &table);

        // Black, Red (deduped), Trans-Light Blue -> 43, LBG -> 71, Dark Purple -> 85; the
        // unmapped colours (326, 1062, 9999) are dropped.
        let brick_cols = cat.colors_for_part("3001.dat", &[]).unwrap();
        assert_eq!(
            brick_cols,
            &[ColorId(0), ColorId(4), ColorId(43), ColorId(71), ColorId(85)]
        );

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

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn gunzip_capped_accepts_data_at_the_cap() {
        let data = vec![b'a'; 1000];
        assert_eq!(gunzip_capped(&gzip(&data), 1000).unwrap(), data);
    }

    #[test]
    fn gunzip_capped_rejects_data_over_the_cap() {
        let data = vec![b'a'; 1001];
        assert!(gunzip_capped(&gzip(&data), 1000).is_err());
    }
}
