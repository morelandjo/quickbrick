//! Clean-room parser for the public LDCad Snap Meta format (`0 !LDCAD SNAP_*`).
//!
//! Reference: <https://www.melkert.net/LDCad/tech/meta> (public specification).
//! LDCad Shadow Library data is CC BY-SA 4.0 and downloaded at runtime, never bundled.

use crate::connector::{ConnectivitySource, Connector, ConnectorKind, Gender, PartConnectivity};
use quickbrick_core::{Mat3A, PartId, Vec3, Vec3A};

/// How a snap shape may be inherited through a scaled reference (`scale` parameter).
///
/// Per the snap meta documentation: `none` (the default) drops the info when scaling is
/// detected, `YOnly` allows scaling along the shape's Y axis, `ROnly` allows symmetric radial
/// scaling, and `YandR` allows either.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScalePolicy {
    None,
    YOnly,
    ROnly,
    YAndR,
}

/// How a snap shape is inherited through a mirroring reference (`mirror` parameter).
///
/// Per the documentation: `none` drops the info when mirroring is detected, `cor` corrects it by
/// flipping one radius axis. The default is `cor` for `SNAP_CYL` and `none` for the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MirrorPolicy {
    None,
    Correct,
}

/// One snap shape in file-local coordinates together with its inheritance rules.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SnapItem {
    pub(crate) connector: Connector,
    pub(crate) scale: ScalePolicy,
    pub(crate) mirror: MirrorPolicy,
}

/// A parsed `0 !LDCAD SNAP_*` meta line.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ShadowMeta {
    /// `SNAP_CLEAR`: flush inherited/gathered snap info, all of it or only one `id`.
    Clear(Option<String>),
    /// A shape meta (`SNAP_CYL` expands to one item per grid position).
    Snap(Vec<SnapItem>),
    /// `SNAP_INCL`: include another shadow file's own snap info at `pos`/`ori`/`scale`, once per
    /// grid position.
    Include {
        reference: String,
        pos: Vec3,
        ori: Mat3A,
        scale: Vec3,
        grid: Vec<Vec3>,
        id: Option<String>,
    },
}

/// Parse every `0 !LDCAD SNAP_*` line of a shadow file, in file order.
pub(crate) fn parse_shadow_metas(shadow_text: &str) -> Vec<ShadowMeta> {
    let mut metas = Vec::new();

    for raw_line in shadow_text.lines() {
        let trimmed = raw_line.trim_start_matches('\u{FEFF}').trim();
        let Some(after_zero) = trimmed.strip_prefix('0') else {
            continue;
        };
        if !after_zero.starts_with(char::is_whitespace) {
            continue;
        }
        let rest = after_zero.trim_start();
        let Some(after_ldcad) = strip_ci_word(rest, "!LDCAD") else {
            continue;
        };

        let mut parts = after_ldcad.splitn(2, char::is_whitespace);
        let directive = parts.next().unwrap_or_default().to_ascii_uppercase();
        let params_str = parts.next().unwrap_or_default();
        let params = parse_bracket_params(params_str);

        match directive.as_str() {
            "SNAP_CLEAR" => {
                let id = params.get("id").map(|s| (*s).to_owned()).filter(|s| !s.is_empty());
                metas.push(ShadowMeta::Clear(id));
            }
            "SNAP_CYL" => metas.push(ShadowMeta::Snap(emit_snap_cyl(&params))),
            "SNAP_CLP" => metas.push(ShadowMeta::Snap(vec![emit_snap_clp(&params)])),
            "SNAP_FGR" | "SNAP_GEN" => metas.push(ShadowMeta::Snap(vec![emit_snap_generic(&directive, &params)])),
            "SNAP_INCL" => {
                let Some(reference) = params.get("ref").map(|s| (*s).to_owned()).filter(|s| !s.is_empty()) else {
                    continue;
                };
                metas.push(ShadowMeta::Include {
                    reference,
                    pos: params.get("pos").and_then(|s| parse_vec3(s)).unwrap_or(Vec3::ZERO),
                    ori: params.get("ori").and_then(|s| parse_ori(s)).unwrap_or(Mat3A::IDENTITY),
                    scale: params.get("scale").and_then(|s| parse_vec3(s)).unwrap_or(Vec3::ONE),
                    grid: expand_grid_offsets(params.get("grid").copied()),
                    id: params.get("id").map(|s| (*s).to_owned()),
                });
            }
            _ => {}
        }
    }

    metas
}

/// Remove gathered items matching a `SNAP_CLEAR` (all of them when `id` is `None`).
pub(crate) fn apply_clear(items: &mut Vec<SnapItem>, id: Option<&str>) {
    match id {
        Some(target) => items.retain(|i| i.connector.id.as_deref() != Some(target)),
        None => items.clear(),
    }
}

/// Parse `0 !LDCAD SNAP_*` lines from a single LDCad shadow `.dat` file into [`PartConnectivity`].
///
/// This reads only the given text: inheritance through type-1 references and `SNAP_INCL` need a
/// resolver, see [`crate::collect_shadow_connectivity`]. Returns `None` if the text contains no
/// LDCad snap directives.
pub fn parse_shadow_connectivity(part: PartId, shadow_text: &str) -> Option<PartConnectivity> {
    let metas = parse_shadow_metas(shadow_text);
    if metas.is_empty() {
        return None;
    }
    let mut items: Vec<SnapItem> = Vec::new();
    for meta in metas {
        match meta {
            ShadowMeta::Clear(id) => apply_clear(&mut items, id.as_deref()),
            ShadowMeta::Snap(new) => items.extend(new),
            ShadowMeta::Include { .. } => {}
        }
    }
    let connectors = items.into_iter().map(|i| i.connector).collect();
    Some(PartConnectivity::new(part, connectors, ConnectivitySource::Shadow))
}

fn parse_scale_policy(params: &std::collections::HashMap<String, &str>) -> ScalePolicy {
    match params.get("scale").map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("yonly") => ScalePolicy::YOnly,
        Some("ronly") => ScalePolicy::ROnly,
        Some("yandr") => ScalePolicy::YAndR,
        _ => ScalePolicy::None,
    }
}

fn parse_mirror_policy(params: &std::collections::HashMap<String, &str>, default: MirrorPolicy) -> MirrorPolicy {
    match params.get("mirror").map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("none") => MirrorPolicy::None,
        Some("cor") => MirrorPolicy::Correct,
        _ => default,
    }
}

fn strip_ci_word<'a>(input: &'a str, word: &str) -> Option<&'a str> {
    if input.len() < word.len() || !input.is_char_boundary(word.len()) {
        return None;
    }
    let (head, tail) = input.split_at(word.len());
    if head.eq_ignore_ascii_case(word) && (tail.is_empty() || tail.starts_with(char::is_whitespace)) {
        Some(tail.trim_start())
    } else {
        None
    }
}

/// Parse `[key=value]` groups into a map (keys lowercased).
fn parse_bracket_params(s: &str) -> std::collections::HashMap<String, &str> {
    let mut map = std::collections::HashMap::new();
    let mut rest = s;
    while let Some(open) = rest.find('[') {
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find(']') else {
            break;
        };
        let content = after_open[..close].trim();
        if let Some((k, v)) = content.split_once('=') {
            map.insert(k.trim().to_ascii_lowercase(), v.trim());
        }
        rest = &after_open[close + 1..];
    }
    map
}

/// LDCad's snap meta docs give `SNAP_CYL` and `SNAP_GEN` a default gender of male, and treat
/// `SNAP_CLP` as female; callers pass that default for a missing or unknown `gender`.
fn parse_gender(params: &std::collections::HashMap<String, &str>, default: Gender) -> Gender {
    match params.get("gender").map(|s| s.to_ascii_uppercase()).as_deref() {
        Some("M") => Gender::Male,
        Some("F") => Gender::Female,
        _ => default,
    }
}

fn parse_vec3(raw: &str) -> Option<Vec3> {
    let nums: Vec<f32> = raw.split_whitespace().filter_map(|t| t.parse::<f32>().ok()).collect();
    if nums.len() >= 3 {
        Some(Vec3::new(nums[0], nums[1], nums[2]))
    } else {
        None
    }
}

fn parse_ori(raw: &str) -> Option<Mat3A> {
    let nums: Vec<f32> = raw.split_whitespace().filter_map(|t| t.parse::<f32>().ok()).collect();
    if nums.len() >= 9 {
        // LDraw row-major 3x3: [a, b, c, d, e, f, g, h, i]
        Some(Mat3A::from_cols(
            Vec3A::new(nums[0], nums[3], nums[6]),
            Vec3A::new(nums[1], nums[4], nums[7]),
            Vec3A::new(nums[2], nums[5], nums[8]),
        ))
    } else {
        None
    }
}

/// Expand an LDCad `[grid=...]` value into offsets in the meta's local X/Z plane.
///
/// Per LDCad's snap meta documentation (melkert.net/LDCad/tech/meta, `grid` parameter of
/// `SNAP_CYL` and `SNAP_INCL`): the value is `Xcnt Zcnt Xstep Zstep`; each count may be
/// preceded by a `C` to centre the grid on that axis around `pos`, and without `C` the axis
/// "will add to the pos parameter" (it starts at `pos` and steps in the positive direction).
/// Only X and Z are given because snap info is Y-axis oriented. No other modes are defined.
/// The documented form separates the prefix (`C 4 C 8 20 20`); an attached `C4` is also accepted.
/// A missing or malformed grid yields a single offset at the origin.
pub(crate) fn expand_grid_offsets(raw: Option<&str>) -> Vec<Vec3> {
    let Some(raw) = raw else {
        return vec![Vec3::ZERO];
    };
    match parse_grid(raw) {
        Some(((x_centre, x_cnt), (z_centre, z_cnt), x_step, z_step)) => {
            let xs = axis_offsets(x_centre, x_cnt, x_step);
            let zs = axis_offsets(z_centre, z_cnt, z_step);
            let mut out = Vec::with_capacity(xs.len() * zs.len());
            for &z in &zs {
                for &x in &xs {
                    out.push(Vec3::new(x, 0.0, z));
                }
            }
            out
        }
        None => vec![Vec3::ZERO],
    }
}

type GridAxis = (bool, usize);

fn parse_grid(raw: &str) -> Option<(GridAxis, GridAxis, f32, f32)> {
    let mut tokens = raw.split_whitespace().peekable();
    let mut axis = || -> Option<GridAxis> {
        let tok = tokens.next()?;
        let (centre, count_tok) = if tok.eq_ignore_ascii_case("C") {
            (true, tokens.next()?)
        } else if let Some(rest) = tok.strip_prefix(['C', 'c']) {
            (true, rest)
        } else {
            (false, tok)
        };
        let count = count_tok.parse::<usize>().ok()?;
        (count >= 1).then_some((centre, count))
    };
    let x = axis()?;
    let z = axis()?;
    let x_step = tokens.next()?.parse::<f32>().ok()?;
    let z_step = tokens.next()?.parse::<f32>().ok()?;
    Some((x, z, x_step, z_step))
}

fn axis_offsets(centre: bool, count: usize, step: f32) -> Vec<f32> {
    let start = if centre {
        -((count as f32 - 1.0) * 0.5) * step
    } else {
        0.0
    };
    (0..count).map(|i| start + (i as f32) * step).collect()
}

/// Classify an LDCad `SNAP_CYL` section list into kind, radius and total length.
///
/// Per the snap meta documentation, `secs` is a sequence of `shape radius length` blocks listed
/// along -Y: `R` round, `A` axle, `S` square, and `_L` / `L_` flexible radius extensions of the
/// previous / next block (e.g. a pin hole is `R 8 2 R 6 16 R 8 2`). Every block is read:
/// - any `A` block makes it an axle (hole); any `S` block makes it a generic square shape;
/// - otherwise it is all-round: a stud/anti-stud when every main block has a stud radius
///   (5..=6.5) and the total length is at most 6, else a pin (hole).
///
/// Radius is that of the longest main block; length is the sum of the main block lengths.
/// `_L` / `L_` blocks only extend a neighbour's radius, so they do not affect the result.
fn classify_cyl(gender: Gender, secs: Option<&str>) -> (ConnectorKind, f32, f32) {
    let default_kind = |gender| match gender {
        Gender::Male => ConnectorKind::Stud,
        Gender::Female => ConnectorKind::Tube,
        Gender::Neutral => ConnectorKind::Generic("CYL".to_owned()),
    };

    let tokens: Vec<&str> = secs.map(|s| s.split_whitespace().collect()).unwrap_or_default();
    let mut blocks: Vec<(String, f32, f32)> = Vec::new();
    for chunk in tokens.chunks(3) {
        let [shape, radius, length] = chunk else {
            break;
        };
        let (Ok(radius), Ok(length)) = (radius.parse::<f32>(), length.parse::<f32>()) else {
            break;
        };
        let shape = shape.to_ascii_uppercase();
        if shape == "_L" || shape == "L_" {
            continue;
        }
        blocks.push((shape, radius, length));
    }

    if blocks.is_empty() {
        return (default_kind(gender), 6.0, 4.0);
    }

    let total_length: f32 = blocks.iter().map(|b| b.2).sum();
    let radius = blocks
        .iter()
        .fold(None::<&(String, f32, f32)>, |best, b| match best {
            Some(cur) if cur.2 >= b.2 => Some(cur),
            _ => Some(b),
        })
        .map_or(6.0, |b| b.1);
    let any = |letter: &str| blocks.iter().any(|b| b.0 == letter);
    let all_stud_radius = blocks.iter().all(|b| (5.0..=6.5).contains(&b.1));

    let kind = if any("A") {
        match gender {
            Gender::Male => ConnectorKind::Axle,
            Gender::Female => ConnectorKind::AxleHole,
            Gender::Neutral => ConnectorKind::Generic("CYL:A".to_owned()),
        }
    } else if any("S") {
        ConnectorKind::Generic("CYL:S".to_owned())
    } else if blocks.iter().all(|b| b.0 == "R") {
        match (gender, all_stud_radius && total_length <= 6.0) {
            (Gender::Male, true) => ConnectorKind::Stud,
            (Gender::Female, true) => ConnectorKind::Tube,
            (Gender::Male, false) => ConnectorKind::Pin,
            (Gender::Female, false) => ConnectorKind::PinHole,
            (Gender::Neutral, _) => ConnectorKind::Generic("CYL:R".to_owned()),
        }
    } else {
        let shapes: Vec<&str> = blocks.iter().map(|b| b.0.as_str()).collect();
        ConnectorKind::Generic(format!("CYL:{}", shapes.join("")))
    };

    (kind, radius, total_length)
}

fn emit_snap_cyl(params: &std::collections::HashMap<String, &str>) -> Vec<SnapItem> {
    let gender = parse_gender(params, Gender::Male);
    let base_pos = params.get("pos").and_then(|s| parse_vec3(s)).unwrap_or(Vec3::ZERO);
    let ori = params.get("ori").and_then(|s| parse_ori(s)).unwrap_or(Mat3A::IDENTITY);
    let (kind, radius, length) = classify_cyl(gender, params.get("secs").copied());
    let id = params.get("id").map(|s| (*s).to_owned());
    let scale = parse_scale_policy(params);
    let mirror = parse_mirror_policy(params, MirrorPolicy::Correct);

    expand_grid_offsets(params.get("grid").copied())
        .into_iter()
        .map(|offset| SnapItem {
            connector: Connector {
                kind: kind.clone(),
                gender,
                position: base_pos + ori.mul_vec3(offset),
                orientation: ori,
                radius,
                length,
                id: id.clone(),
            },
            scale,
            mirror,
        })
        .collect()
}

fn emit_snap_clp(params: &std::collections::HashMap<String, &str>) -> SnapItem {
    let gender = parse_gender(params, Gender::Female);
    let base_pos = params.get("pos").and_then(|s| parse_vec3(s)).unwrap_or(Vec3::ZERO);
    let ori = params.get("ori").and_then(|s| parse_ori(s)).unwrap_or(Mat3A::IDENTITY);
    let radius = params.get("radius").and_then(|s| s.parse::<f32>().ok()).unwrap_or(4.0);
    let length = params.get("length").and_then(|s| s.parse::<f32>().ok()).unwrap_or(8.0);
    let kind = match gender {
        Gender::Male => ConnectorKind::Bar,
        Gender::Female => ConnectorKind::Clip,
        Gender::Neutral => ConnectorKind::Generic("CLP".to_owned()),
    };

    // The documentation defines `grid` only for SNAP_CYL and SNAP_INCL, so clips place once.
    SnapItem {
        connector: Connector {
            kind,
            gender,
            position: base_pos,
            orientation: ori,
            radius,
            length,
            id: params.get("id").map(|s| (*s).to_owned()),
        },
        scale: parse_scale_policy(params),
        mirror: parse_mirror_policy(params, MirrorPolicy::None),
    }
}

fn emit_snap_generic(directive: &str, params: &std::collections::HashMap<String, &str>) -> SnapItem {
    let gender = parse_gender(
        params,
        if directive == "SNAP_GEN" {
            Gender::Male
        } else {
            Gender::Neutral
        },
    );
    let base_pos = params.get("pos").and_then(|s| parse_vec3(s)).unwrap_or(Vec3::ZERO);
    let ori = params.get("ori").and_then(|s| parse_ori(s)).unwrap_or(Mat3A::IDENTITY);

    // No `grid` parameter is documented for SNAP_FGR / SNAP_GEN: one placement.
    SnapItem {
        connector: Connector {
            kind: ConnectorKind::Generic(directive.to_owned()),
            gender,
            position: base_pos,
            orientation: ori,
            radius: 0.0,
            length: 0.0,
            id: params.get("id").map(|s| (*s).to_owned()),
        },
        scale: parse_scale_policy(params),
        mirror: parse_mirror_policy(params, MirrorPolicy::None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_reads_every_secs_block() {
        // Technic pin hole: counter-bores around a pin-radius bore. The first block alone
        // (R 8 2) would look like neither; all three give a 20 LDU pin hole of radius 6.
        let (kind, radius, length) = classify_cyl(Gender::Female, Some("R 8 2 R 6 16 R 8 2"));
        assert_eq!(kind, ConnectorKind::PinHole);
        assert_eq!((radius, length), (6.0, 20.0));
        // An axle block after a round block still makes an axle hole.
        let (kind, _, length) = classify_cyl(Gender::Female, Some("R 8 2 A 6 18"));
        assert_eq!(kind, ConnectorKind::AxleHole);
        assert_eq!(length, 20.0);
        // Flex extension blocks do not count; a plain stud stays a stud.
        let (kind, _, length) = classify_cyl(Gender::Male, Some("R 6 4 _L 6.5 1"));
        assert_eq!((kind, length), (ConnectorKind::Stud, 4.0));
        // Two stud-radius blocks totalling over 6 LDU are a pin, not a stud.
        let (kind, _, _) = classify_cyl(Gender::Male, Some("R 6 4 R 6 4"));
        assert_eq!(kind, ConnectorKind::Pin);
    }

    fn positions(text: &str) -> Vec<(f32, f32, f32)> {
        parse_shadow_connectivity(PartId::from("t.dat"), text)
            .map(|c| {
                c.connectors
                    .iter()
                    .map(|k| (k.position.x, k.position.y, k.position.z))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn missing_gender_uses_documented_defaults() {
        let genders = |text: &str| -> Vec<Gender> {
            parse_shadow_connectivity(PartId::from("t.dat"), text)
                .map(|c| c.connectors.iter().map(|k| k.gender).collect())
                .unwrap_or_default()
        };
        assert_eq!(genders("0 !LDCAD SNAP_CYL [secs=R 6 4]\n"), vec![Gender::Male]);
        assert_eq!(genders("0 !LDCAD SNAP_GEN [bounding=box 4 4 4]\n"), vec![Gender::Male]);
        assert_eq!(
            genders("0 !LDCAD SNAP_CLP [radius=4] [length=8]\n"),
            vec![Gender::Female]
        );
        assert_eq!(
            genders("0 !LDCAD SNAP_CYL [gender=F] [secs=R 8 4]\n"),
            vec![Gender::Female]
        );
    }

    #[test]
    fn plain_grid_steps_from_pos() {
        let got = positions("0 !LDCAD SNAP_CYL [gender=M] [secs=R 6 4] [pos=5 0 7] [grid=2 2 20 20]\n");
        assert_eq!(
            got,
            vec![(5.0, 0.0, 7.0), (25.0, 0.0, 7.0), (5.0, 0.0, 27.0), (25.0, 0.0, 27.0)]
        );
    }

    #[test]
    fn centred_grid_per_axis() {
        // X centred (3 → -20, 0, 20), Z not centred (2 → 0, 10).
        let got = positions("0 !LDCAD SNAP_CYL [gender=M] [secs=R 6 4] [grid=C 3 2 20 10]\n");
        assert_eq!(
            got,
            vec![
                (-20.0, 0.0, 0.0),
                (0.0, 0.0, 0.0),
                (20.0, 0.0, 0.0),
                (-20.0, 0.0, 10.0),
                (0.0, 0.0, 10.0),
                (20.0, 0.0, 10.0),
            ]
        );
        // Attached prefix is accepted too.
        assert_eq!(positions("0 !LDCAD SNAP_CYL [grid=C2 C2 20 20]\n").len(), 4);
    }

    #[test]
    fn grid_follows_ori_and_rejects_undocumented_modes() {
        // ori rotates local +X onto -Z.
        let got = positions("0 !LDCAD SNAP_CYL [ori=0 0 1 0 1 0 -1 0 0] [grid=2 1 20 20]\n");
        assert_eq!(got.len(), 2);
        assert!((got[1].2 + 20.0).abs() < 1e-5 && got[1].0.abs() < 1e-5);
        // `B`/`E` are not documented modes: the grid is malformed and places once.
        assert_eq!(positions("0 !LDCAD SNAP_CYL [grid=B 2 E 2 20 20]\n").len(), 1);
    }
}
