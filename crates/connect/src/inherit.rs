//! Snap-info inheritance through LDraw type-1 references and `SNAP_INCL` (D5).
//!
//! In the LDCad Shadow Library most snap metas live on primitives and subparts (for example
//! `stud.dat`); a part inherits them through the type-1 lines of its LDraw file. LDCad's snap meta
//! documentation describes this as "inherited snap information" that `SNAP_CLEAR` can flush and
//! `SNAP_INCL` can add to (non-recursively), and the `scale` / `mirror` parameters decide whether
//! a shape survives a scaled or mirrored reference.
//!
//! This crate does not read files: the caller supplies a [`SnapResolver`] that returns a file's
//! LDraw text and its shadow text by LDraw name.

use crate::connector::{ConnectivitySource, PartConnectivity};
use crate::shadow::{MirrorPolicy, ScalePolicy, ShadowMeta, SnapItem, apply_clear, parse_shadow_metas};
use quickbrick_core::{Affine3A, Mat3A, PartId, Vec3A, transform_from_ldraw};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Maximum type-1 nesting depth followed; deeper references are ignored (guards bad data).
const MAX_DEPTH: usize = 64;

/// Tolerance for detecting scaling in a reference transform.
const SCALE_EPS: f32 = 1e-3;

/// Supplies file contents for snap-info collection, keyed by LDraw file name.
///
/// Names are passed normalised: trimmed, lowercase, `/` separators, as written in type-1 lines
/// (`3001.dat`, `s/3001s01.dat`, `stud.dat`, `48/4-4cyli.dat`). Return `None` when the file does
/// not exist in that library.
pub trait SnapResolver {
    /// The file's LDraw text (from the official LDraw library); its type-1 lines are followed.
    fn ldraw_text(&self, name: &str) -> Option<String>;
    /// The file's LDCad shadow text (from the shadow library), if it has one.
    fn shadow_text(&self, name: &str) -> Option<String>;
}

/// In-memory [`SnapResolver`] for tests and callers that already hold the texts.
#[derive(Debug, Clone, Default)]
pub struct MemorySnapResolver {
    ldraw: HashMap<String, String>,
    shadow: HashMap<String, String>,
}

impl MemorySnapResolver {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a file's LDraw text.
    pub fn with_ldraw(mut self, name: &str, text: &str) -> Self {
        self.ldraw.insert(normalise_name(name), text.to_owned());
        self
    }

    /// Register a file's shadow text.
    pub fn with_shadow(mut self, name: &str, text: &str) -> Self {
        self.shadow.insert(normalise_name(name), text.to_owned());
        self
    }
}

impl SnapResolver for MemorySnapResolver {
    fn ldraw_text(&self, name: &str) -> Option<String> {
        self.ldraw.get(&normalise_name(name)).cloned()
    }

    fn shadow_text(&self, name: &str) -> Option<String> {
        self.shadow.get(&normalise_name(name)).cloned()
    }
}

/// Collect a part's shadow snap info: its own shadow metas plus everything inherited through the
/// type-1 references of its LDraw file (recursively) and through `SNAP_INCL`.
///
/// Returns `None` when neither the part nor anything it references contributes snap info, so the
/// caller can fall back to inference.
pub fn collect_shadow_connectivity(part: PartId, resolver: &dyn SnapResolver) -> Option<PartConnectivity> {
    let mut collector = Collector {
        resolver,
        cache: HashMap::new(),
        stack: HashSet::new(),
    };
    let gathered = collector.gather(part.as_str(), 0);
    if !gathered.has_snap {
        return None;
    }
    let connectors = gathered.items.iter().map(|i| i.connector.clone()).collect();
    Some(PartConnectivity::new(part, connectors, ConnectivitySource::Shadow))
}

#[derive(Debug, Default)]
struct Gathered {
    items: Vec<SnapItem>,
    /// The file's own shadow has snap metas, or it inherited at least one shape.
    has_snap: bool,
}

struct Collector<'a> {
    resolver: &'a dyn SnapResolver,
    cache: HashMap<String, Rc<Gathered>>,
    /// Files currently being gathered; a reference back into this set is a cycle and is skipped.
    stack: HashSet<String>,
}

impl Collector<'_> {
    fn gather(&mut self, name: &str, depth: usize) -> Rc<Gathered> {
        let key = normalise_name(name);
        if let Some(hit) = self.cache.get(&key) {
            return Rc::clone(hit);
        }
        if depth > MAX_DEPTH || !self.stack.insert(key.clone()) {
            return Rc::new(Gathered::default());
        }

        let mut out = Gathered::default();

        // 1. Inherit from type-1 references of the LDraw file.
        if let Some(text) = self.resolver.ldraw_text(&key) {
            for (child, transform) in type1_refs(&text) {
                let sub = self.gather(&child, depth + 1);
                for item in &sub.items {
                    if let Some(moved) = transform_item(item, &transform) {
                        out.items.push(moved);
                    }
                }
            }
        }
        out.has_snap = !out.items.is_empty();

        // 2. Apply this file's own shadow metas in order.
        if let Some(shadow) = self.resolver.shadow_text(&key) {
            let metas = parse_shadow_metas(&shadow);
            out.has_snap |= !metas.is_empty();
            for meta in metas {
                match meta {
                    ShadowMeta::Clear(id) => apply_clear(&mut out.items, id.as_deref()),
                    ShadowMeta::Snap(items) => out.items.extend(items),
                    ShadowMeta::Include {
                        reference,
                        pos,
                        ori,
                        scale,
                        grid,
                        id,
                    } => {
                        let included = self.own_snaps(&reference);
                        let local = Mat3A::from_cols(ori.x_axis * scale.x, ori.y_axis * scale.y, ori.z_axis * scale.z);
                        for offset in grid {
                            let transform = Affine3A {
                                matrix3: local,
                                translation: Vec3A::from(pos + ori.mul_vec3(offset)),
                            };
                            for item in &included {
                                if let Some(mut moved) = transform_item(item, &transform) {
                                    if id.is_some() {
                                        moved.connector.id.clone_from(&id);
                                    }
                                    out.items.push(moved);
                                }
                            }
                        }
                    }
                }
            }
        }

        self.stack.remove(&key);
        let out = Rc::new(out);
        self.cache.insert(key, Rc::clone(&out));
        out
    }

    /// The snap shapes a shadow file states itself (for `SNAP_INCL`, which the documentation says
    /// is done non-recursively): its shape metas and clears, but not its own includes or anything
    /// it inherits through type-1 references.
    fn own_snaps(&self, name: &str) -> Vec<SnapItem> {
        let Some(shadow) = self.resolver.shadow_text(&normalise_name(name)) else {
            return Vec::new();
        };
        let mut items = Vec::new();
        for meta in parse_shadow_metas(&shadow) {
            match meta {
                ShadowMeta::Clear(id) => apply_clear(&mut items, id.as_deref()),
                ShadowMeta::Snap(new) => items.extend(new),
                ShadowMeta::Include { .. } => {}
            }
        }
        items
    }
}

/// Move a snap item into the parent's frame, applying its `scale` / `mirror` inheritance rules.
/// Returns `None` when the rules say the shape is not inherited through this transform.
fn transform_item(item: &SnapItem, transform: &Affine3A) -> Option<SnapItem> {
    let c = &item.connector;
    let m = transform.matrix3 * c.orientation;
    let (sx, sy, sz) = (m.x_axis.length(), m.y_axis.length(), m.z_axis.length());
    if sx < SCALE_EPS || sy < SCALE_EPS || sz < SCALE_EPS {
        return None;
    }

    let scaled_y = (sy - 1.0).abs() > SCALE_EPS;
    let scaled_r = (sx - 1.0).abs() > SCALE_EPS || (sz - 1.0).abs() > SCALE_EPS;
    let radial_uniform = (sx - sz).abs() <= SCALE_EPS;
    let allowed = match item.scale {
        ScalePolicy::None => !scaled_y && !scaled_r,
        ScalePolicy::YOnly => !scaled_r,
        ScalePolicy::ROnly => !scaled_y && radial_uniform,
        ScalePolicy::YAndR => radial_uniform,
    };
    if !allowed {
        return None;
    }

    let mut x_axis = m.x_axis / sx;
    let y_axis = m.y_axis / sy;
    let z_axis = m.z_axis / sz;
    if m.determinant() < 0.0 {
        match item.mirror {
            MirrorPolicy::None => return None,
            // Flip one radius axis so the frame is a proper rotation again.
            MirrorPolicy::Correct => x_axis = -x_axis,
        }
    }

    let mut moved = item.clone();
    moved.connector.position = transform.transform_point3(c.position);
    moved.connector.orientation = Mat3A::from_cols(x_axis, y_axis, z_axis);
    moved.connector.radius = c.radius * sx;
    moved.connector.length = c.length * sy;
    Some(moved)
}

/// Extract `(file name, transform)` from every type-1 line of an LDraw file.
fn type1_refs(text: &str) -> Vec<(String, Affine3A)> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim_start_matches('\u{FEFF}').trim();
        let mut tokens = line.split_whitespace();
        if tokens.next() != Some("1") {
            continue;
        }
        let _colour = tokens.next();
        let mut m = [0.0f32; 12];
        let mut ok = true;
        for slot in &mut m {
            match tokens.next().and_then(|t| t.parse::<f32>().ok()) {
                Some(v) => *slot = v,
                None => {
                    ok = false;
                    break;
                }
            }
        }
        let name = tokens.collect::<Vec<_>>().join(" ");
        if ok && !name.is_empty() {
            out.push((name, transform_from_ldraw(m)));
        }
    }
    out
}

fn normalise_name(name: &str) -> String {
    name.trim().replace('\\', "/").to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connector::ConnectorKind;
    use quickbrick_core::Vec3;

    fn approx(a: Vec3, b: Vec3) -> bool {
        (a - b).length() < 1e-4
    }

    const STUD_SHADOW: &str = "0 !LDCAD SNAP_CYL [ID=studC] [gender=M] [caps=one] [secs=R 6 4]\n";

    #[test]
    fn part_inherits_stud_primitive_at_each_reference() {
        let resolver = MemorySnapResolver::new()
            .with_ldraw(
                "9999.dat",
                "0 Test part\n\
                 1 16 10 0 -10 1 0 0 0 1 0 0 0 1 stud.dat\n\
                 1 16 -30 8 20 0 0 1 0 1 0 -1 0 0 STUD.DAT\n\
                 3 16 0 0 0 1 0 0 0 0 1\n",
            )
            .with_ldraw("stud.dat", "0 Stud\n4 16 1 0 0 0 0 1 -1 0 0 0 0 -1\n")
            .with_shadow("stud.dat", STUD_SHADOW);

        let conn = collect_shadow_connectivity(PartId::from("9999.dat"), &resolver).unwrap();
        assert_eq!(conn.source, ConnectivitySource::Shadow);
        assert_eq!(conn.studs().count(), 2);
        assert!(approx(conn.connectors[0].position, Vec3::new(10.0, 0.0, -10.0)));
        assert!(approx(conn.connectors[1].position, Vec3::new(-30.0, 8.0, 20.0)));
        // The second reference is rotated 90 degrees about Y: local X maps onto -Z.
        assert!(approx(
            conn.connectors[1].orientation.x_axis.into(),
            Vec3::new(0.0, 0.0, -1.0)
        ));
        assert_eq!(conn.connectors[0].id.as_deref(), Some("studC"));
    }

    #[test]
    fn inheritance_is_recursive_and_clear_flushes_it() {
        let resolver = MemorySnapResolver::new()
            .with_ldraw("a.dat", "1 16 0 -8 0 1 0 0 0 1 0 0 0 1 s/sub.dat\n")
            .with_ldraw("s/sub.dat", "1 16 20 0 0 1 0 0 0 1 0 0 0 1 stud.dat\n")
            .with_shadow("stud.dat", STUD_SHADOW)
            .with_ldraw("b.dat", "1 16 0 0 0 1 0 0 0 1 0 0 0 1 s\\sub.dat\n")
            .with_shadow("b.dat", "0 !LDCAD SNAP_CLEAR [id=studC]\n");

        let a = collect_shadow_connectivity(PartId::from("a.dat"), &resolver).unwrap();
        assert_eq!(a.connectors.len(), 1);
        assert!(approx(a.connectors[0].position, Vec3::new(20.0, -8.0, 0.0)));

        // b's own SNAP_CLEAR removes the inherited stud but still counts as shadow data.
        let b = collect_shadow_connectivity(PartId::from("b.dat"), &resolver).unwrap();
        assert!(b.connectors.is_empty());
    }

    #[test]
    fn scaled_or_mirrored_reference_follows_scale_and_mirror_rules() {
        let resolver = MemorySnapResolver::new()
            // Y-scaled reference: default scale=none drops the shape.
            .with_ldraw("scaled.dat", "1 16 0 0 0 1 0 0 0 -5 0 0 0 1 stud.dat\n")
            // Mirrored (det < 0) but unscaled: SNAP_CYL defaults to mirror=cor and is kept.
            .with_ldraw("mirrored.dat", "1 16 0 0 0 -1 0 0 0 1 0 0 0 1 stud.dat\n")
            .with_ldraw("clipm.dat", "1 16 0 0 0 -1 0 0 0 1 0 0 0 1 clip.dat\n")
            .with_shadow("stud.dat", STUD_SHADOW)
            .with_shadow("clip.dat", "0 !LDCAD SNAP_CLP [radius=4] [length=8]\n");

        assert!(collect_shadow_connectivity(PartId::from("scaled.dat"), &resolver).is_none());
        let mirrored = collect_shadow_connectivity(PartId::from("mirrored.dat"), &resolver).unwrap();
        assert_eq!(mirrored.studs().count(), 1);
        assert!(mirrored.connectors[0].orientation.determinant() > 0.0);
        // SNAP_CLP defaults to mirror=none: dropped.
        assert!(collect_shadow_connectivity(PartId::from("clipm.dat"), &resolver).is_none());
    }

    #[test]
    fn snap_incl_places_referenced_snaps_with_transform_and_grid() {
        let resolver = MemorySnapResolver::new()
            .with_shadow(
                "brick.dat",
                "0 !LDCAD SNAP_INCL [id=holes] [ref=hole.dat] [pos=-50 10 0] [ori=0 -1 0 0 0 -1 1 0 0] [grid=C 1 C 3 20 20]\n",
            )
            .with_shadow(
                "hole.dat",
                "0 !LDCAD SNAP_CYL [gender=F] [secs=R 8 2 R 6 16 R 8 2] [pos=0 0 0]\n\
                 0 !LDCAD SNAP_INCL [ref=other.dat]\n",
            )
            .with_shadow("other.dat", STUD_SHADOW);

        let conn = collect_shadow_connectivity(PartId::from("brick.dat"), &resolver).unwrap();
        // Non-recursive: other.dat's stud is not pulled in; 3 grid copies of the hole.
        assert_eq!(conn.connectors.len(), 3);
        assert!(conn.connectors.iter().all(|c| c.kind == ConnectorKind::PinHole));
        assert!(conn.connectors.iter().all(|c| c.id.as_deref() == Some("holes")));
        // Grid Z offsets -20, 0, 20 in the ori frame: ori maps local Z to world -Y.
        let mut ys: Vec<f32> = conn.connectors.iter().map(|c| c.position.y).collect();
        ys.sort_by(f32::total_cmp);
        assert_eq!(ys, vec![-10.0, 10.0, 30.0]);
        assert!(
            conn.connectors
                .iter()
                .all(|c| c.position.x == -50.0 && c.position.z == 0.0)
        );
        // ori maps the cylinder's local Y axis onto world -X.
        assert!(approx(
            conn.connectors[0].orientation.y_axis.into(),
            Vec3::new(-1.0, 0.0, 0.0)
        ));
    }

    #[test]
    fn reference_cycle_terminates() {
        let resolver = MemorySnapResolver::new()
            .with_ldraw(
                "a.dat",
                "1 16 0 0 0 1 0 0 0 1 0 0 0 1 b.dat\n1 16 0 0 0 1 0 0 0 1 0 0 0 1 stud.dat\n",
            )
            .with_ldraw("b.dat", "1 16 0 0 0 1 0 0 0 1 a.dat\n")
            .with_ldraw("self.dat", "1 16 0 0 0 1 0 0 0 1 self.dat\n")
            .with_shadow("stud.dat", STUD_SHADOW);

        let a = collect_shadow_connectivity(PartId::from("a.dat"), &resolver).unwrap();
        assert_eq!(a.studs().count(), 1);
        assert!(collect_shadow_connectivity(PartId::from("self.dat"), &resolver).is_none());
    }

    #[test]
    fn no_snap_data_anywhere_gives_none() {
        let resolver = MemorySnapResolver::new().with_ldraw("plain.dat", "1 16 0 0 0 1 0 0 0 1 box.dat\n");
        assert!(collect_shadow_connectivity(PartId::from("plain.dat"), &resolver).is_none());
    }
}
