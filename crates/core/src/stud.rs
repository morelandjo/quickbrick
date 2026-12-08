//! Classification of official LDraw `stud*.dat` primitives by file name.
//!
//! One shared table used by connectivity inference (`quickbrick-connect`) and stud level-of-detail
//! simplification (`quickbrick-ldraw`). Names and geometry were checked against the official
//! LDraw library (`complete.zip`, `p/` and `p/8/`): each entry below was read from the
//! primitive's header and the primitives it references. Only LDraw library data was used.
//!
//! Two questions are answered, and they differ:
//! - [`is_male_system_stud`]: does a reference to this primitive mark one male *system* stud
//!   connection point (the 20 LDU stud grid)? Used for connectivity.
//! - [`is_standard_stud`]: is the primitive's outer envelope the standard stud, a full cylinder of
//!   12 LDU diameter and 4 LDU height, so it can be swapped for a low-poly stud? Used for LOD.
//!
//! Every standard stud is a male system stud; the converse does not hold (truncated studs on
//! round parts, Scala studs).

/// Kind of male system stud primitive, from [`classify_stud_primitive`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StudPrimitive {
    /// Male system stud whose outer envelope is a full 12 LDU diameter x 4 LDU high cylinder.
    /// Inner detail (logo, open hole, dot pattern, electric contact, edge notch) differs.
    Standard,
    /// Male system stud with another outer shape: truncated or partial (round and octagonal
    /// parts) or a Scala stud whose extra geometry surrounds a nested standard stud.
    NonStandard,
}

/// Standard-envelope male studs: `stud`/`studa` (closed), `stud-logo*` and `stud26` (closed
/// with/without logo), `stud2*` (open, outer radius 6), `studp01` (dot pattern), `stud9` (open
/// with small holes), `studel` (electric contact), `studh`/`studhl`/`studhr` (edge notch; the
/// last two reference `studh`). All are radius 6, `y` from 0 to -4.
const STANDARD: &[&str] = &[
    "stud",
    "studa",
    "stud-logo",
    "stud-logo2",
    "stud-logo3",
    "stud-logo4",
    "stud-logo5",
    "stud26",
    "stud2",
    "stud2a",
    "stud2-logo",
    "stud2-logo2",
    "stud2-logo3",
    "stud2-logo4",
    "stud2-logo5",
    "studp01",
    "stud9",
    "studel",
    "studh",
    "studhl",
    "studhr",
];

/// Male system studs with a non-standard envelope: `stud6`/`stud6a` (open, for round 2x2),
/// `stud10`/`stud13`/`stud15` (truncated laterally, 3/4 cylinder), `stud17`/`stud17a`
/// (octagonal parts; `stud17` references `stud17a`), `stud5`/`stud19` (Scala; reference
/// `stud.dat`) and `stud24` (Scala hollow; references `stud2a.dat`).
const NON_STANDARD: &[&str] = &[
    "stud6", "stud6a", "stud10", "stud13", "stud15", "stud17", "stud17a", "stud5", "stud19", "stud24",
];

// Deliberately absent (not male system studs), per their library headers:
// - underside posts/tubes: `stud3*` (solid post), `stud4*` (open tube and fillet/sloped
//   variants), `stud2s*` (sliced tube), `stud12` (underside cross), `stud16*`, `stud18a`,
//   `stud21a`, `stud22a`, `stud23*` (open tubes), `studx`/`studxa` (cross underside studs);
// - other stud systems: Duplo `stud7*`, `stud8*` (tube), `stud11` (underside), `stud20`,
//   `stud27*`, `stud28*`; Quatro `stud14`, `stud25` (tube);
// - `studline` (placeholder without geometry).

/// Lower-case file stem of a sub-file reference: `P\8\Stud.dat` -> `stud`.
fn stem(name: &str) -> Option<String> {
    let norm = name.trim().replace('\\', "/").to_ascii_lowercase();
    let base = norm.rsplit('/').next().unwrap_or(&norm);
    base.strip_suffix(".dat").map(str::to_owned)
}

/// Classify a sub-file reference name (any case, `\` or `/` separators, with or without a
/// `p/`, `8/` or `48/` prefix) as a male system stud primitive, or `None` if it is not one.
pub fn classify_stud_primitive(name: &str) -> Option<StudPrimitive> {
    let stem = stem(name)?;
    if STANDARD.contains(&stem.as_str()) {
        Some(StudPrimitive::Standard)
    } else if NON_STANDARD.contains(&stem.as_str()) {
        Some(StudPrimitive::NonStandard)
    } else {
        None
    }
}

/// `true` if a reference to `name` marks one male system stud connection point.
pub fn is_male_system_stud(name: &str) -> bool {
    classify_stud_primitive(name).is_some()
}

/// `true` if `name` is a male system stud whose outer envelope is the standard 12 LDU diameter
/// x 4 LDU cylinder, so it is safe to replace with a low-poly stud or omit at reduced detail.
pub fn is_standard_stud(name: &str) -> bool {
    classify_stud_primitive(name) == Some(StudPrimitive::Standard)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_studs_are_male_and_lod_safe() {
        for name in [
            "stud.dat",
            "STUD.DAT",
            "p\\8\\stud.dat",
            "stud2.dat",
            "stud2a.dat",
            "stud-logo3.dat",
            "studhl.dat",
        ] {
            assert!(is_male_system_stud(name), "{name}");
            assert!(is_standard_stud(name), "{name}");
        }
    }

    #[test]
    fn truncated_and_scala_studs_are_male_but_not_lod_safe() {
        for name in [
            "stud5.dat",
            "stud6.dat",
            "stud10.dat",
            "stud13.dat",
            "stud15.dat",
            "stud17.dat",
            "stud24.dat",
        ] {
            assert!(is_male_system_stud(name), "{name}");
            assert!(!is_standard_stud(name), "{name}");
        }
    }

    #[test]
    fn underside_tubes_duplo_quatro_and_others_are_not_male_studs() {
        for name in [
            "stud3.dat",
            "stud3a.dat",
            "stud4.dat",
            "stud4a.dat",
            "stud4f1n.dat",
            "stud2s.dat",
            "stud12.dat",
            "stud16.dat",
            "stud18a.dat",
            "stud21a.dat",
            "stud22a.dat",
            "stud23.dat",
            "studxa.dat",
            "stud7.dat",
            "stud8.dat",
            "stud11.dat",
            "stud14.dat",
            "stud20.dat",
            "stud25.dat",
            "studline.dat",
            "4-4cyli.dat",
            "stud",
        ] {
            assert!(!is_male_system_stud(name), "{name}");
            assert!(!is_standard_stud(name), "{name}");
        }
    }
}
