//! Clean-room parser for the public LDCad Snap Meta format (`0 !LDCAD SNAP_*`).
//!
//! Reference: <https://www.melkert.net/LDCad/tech/meta> (public specification).
//! LDCad Shadow Library data is CC BY-SA 4.0 and downloaded at runtime, never bundled.

use crate::connector::{ConnectivitySource, Connector, ConnectorKind, Gender, PartConnectivity};
use quickbrick_core::{Mat3A, PartId, Vec3, Vec3A};

/// Parse `0 !LDCAD SNAP_*` lines from an LDCad shadow `.dat` file into [`PartConnectivity`].
///
/// Returns `None` if the text contains no LDCad snap directives.
pub fn parse_shadow_connectivity(part: PartId, shadow_text: &str) -> Option<PartConnectivity> {
    let mut connectors: Vec<Connector> = Vec::new();
    let mut saw_snap = false;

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
                saw_snap = true;
                if let Some(target_id) = params.get("id") {
                    connectors.retain(|c| c.id.as_deref() != Some(*target_id));
                } else {
                    connectors.clear();
                }
            }
            "SNAP_CYL" => {
                saw_snap = true;
                emit_snap_cyl(&params, &mut connectors);
            }
            "SNAP_CLP" => {
                saw_snap = true;
                emit_snap_clp(&params, &mut connectors);
            }
            "SNAP_FGR" | "SNAP_GEN" => {
                saw_snap = true;
                emit_snap_generic(&directive, &params, &mut connectors);
            }
            _ => {}
        }
    }

    if saw_snap {
        Some(PartConnectivity::new(part, connectors, ConnectivitySource::Shadow))
    } else {
        None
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

fn parse_gender(params: &std::collections::HashMap<String, &str>) -> Gender {
    match params.get("gender").map(|s| s.to_ascii_uppercase()).as_deref() {
        Some("M") => Gender::Male,
        Some("F") => Gender::Female,
        _ => Gender::Neutral,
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

/// Classify an LDCad `SNAP_CYL` section list (`secs=R 6 4` etc.) into kind, radius, length.
fn classify_cyl(gender: Gender, secs: Option<&str>) -> (ConnectorKind, f32, f32) {
    let Some(secs_str) = secs else {
        let kind = match gender {
            Gender::Male => ConnectorKind::Stud,
            Gender::Female => ConnectorKind::Tube,
            Gender::Neutral => ConnectorKind::Generic("CYL".to_owned()),
        };
        return (kind, 6.0, 4.0);
    };

    let tokens: Vec<&str> = secs_str.split_whitespace().collect();
    let shape = tokens.first().copied().unwrap_or("R").to_ascii_uppercase();
    let radius = tokens.get(1).and_then(|t| t.parse::<f32>().ok()).unwrap_or(6.0);
    let length = tokens.get(2).and_then(|t| t.parse::<f32>().ok()).unwrap_or(4.0);

    let kind = match (shape.as_str(), gender) {
        ("A", Gender::Male) => ConnectorKind::Axle,
        ("A", Gender::Female) => ConnectorKind::AxleHole,
        ("R", Gender::Male) if (5.0..=6.5).contains(&radius) && length <= 6.0 => ConnectorKind::Stud,
        ("R", Gender::Female) if (5.0..=6.5).contains(&radius) && length <= 6.0 => ConnectorKind::Tube,
        ("R", Gender::Male) => ConnectorKind::Pin,
        ("R", Gender::Female) => ConnectorKind::PinHole,
        _ => ConnectorKind::Generic(format!("CYL:{shape}")),
    };

    (kind, radius, length)
}

fn emit_snap_cyl(params: &std::collections::HashMap<String, &str>, out: &mut Vec<Connector>) {
    let gender = parse_gender(params);
    let base_pos = params.get("pos").and_then(|s| parse_vec3(s)).unwrap_or(Vec3::ZERO);
    let ori = params.get("ori").and_then(|s| parse_ori(s)).unwrap_or(Mat3A::IDENTITY);
    let (kind, radius, length) = classify_cyl(gender, params.get("secs").copied());
    let id = params.get("id").map(|s| (*s).to_owned());

    for offset in expand_grid_offsets(params.get("grid").copied()) {
        let pos = base_pos + ori.mul_vec3(offset);
        out.push(Connector {
            kind: kind.clone(),
            gender,
            position: pos,
            orientation: ori,
            radius,
            length,
            id: id.clone(),
        });
    }
}

fn emit_snap_clp(params: &std::collections::HashMap<String, &str>, out: &mut Vec<Connector>) {
    let gender = parse_gender(params);
    let base_pos = params.get("pos").and_then(|s| parse_vec3(s)).unwrap_or(Vec3::ZERO);
    let ori = params.get("ori").and_then(|s| parse_ori(s)).unwrap_or(Mat3A::IDENTITY);
    let radius = params.get("radius").and_then(|s| s.parse::<f32>().ok()).unwrap_or(4.0);
    let length = params.get("length").and_then(|s| s.parse::<f32>().ok()).unwrap_or(8.0);
    let kind = match gender {
        Gender::Male => ConnectorKind::Bar,
        Gender::Female => ConnectorKind::Clip,
        Gender::Neutral => ConnectorKind::Generic("CLP".to_owned()),
    };
    let id = params.get("id").map(|s| (*s).to_owned());

    // The documentation defines `grid` only for SNAP_CYL and SNAP_INCL, so clips place once.
    out.push(Connector {
        kind,
        gender,
        position: base_pos,
        orientation: ori,
        radius,
        length,
        id,
    });
}

fn emit_snap_generic(directive: &str, params: &std::collections::HashMap<String, &str>, out: &mut Vec<Connector>) {
    let gender = parse_gender(params);
    let base_pos = params.get("pos").and_then(|s| parse_vec3(s)).unwrap_or(Vec3::ZERO);
    let ori = params.get("ori").and_then(|s| parse_ori(s)).unwrap_or(Mat3A::IDENTITY);
    let id = params.get("id").map(|s| (*s).to_owned());

    // No `grid` parameter is documented for SNAP_FGR / SNAP_GEN: one placement.
    out.push(Connector {
        kind: ConnectorKind::Generic(directive.to_owned()),
        gender,
        position: base_pos,
        orientation: ori,
        radius: 0.0,
        length: 0.0,
        id,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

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
