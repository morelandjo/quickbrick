//! Recursive LDraw part flattening: triangles, edges, conditional lines, and BFC winding (issue #8).

use crate::ast::{BfcCommand, Document, LdrFile, Line, Meta, Winding};
use crate::library::{LibraryError, PartIndex};
use quickbrick_core::{Affine3A, ColorId, PartId, Vec3};
use std::collections::HashMap;
use std::sync::Arc;

const MAX_FLATTEN_DEPTH: usize = 64;

/// Level of detail used when expanding male `stud*.dat` primitives during flattening (issue #19).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum StudDetail {
    /// Expand official `stud*.dat` primitives in full.
    #[default]
    Full,
    /// Replace male `stud*.dat` primitives with a low-poly 6-sided prism (16 triangles, no edges).
    Simplified,
    /// Omit male `stud*.dat` geometry completely (0 triangles, 0 edges).
    Omitted,
}

/// A flattened triangle in part-local LDU coordinates with consistent CCW front-facing winding.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlattenedTriangle {
    pub color: ColorId,
    pub vertices: [Vec3; 3],
    pub normal: Vec3,
    /// `true` if BFC culling applies: every file from the top part down to this triangle is
    /// certified with clipping on. `false` if this file or any ancestor was uncertified or `NOCLIP`.
    pub bfc_culled: bool,
}

/// A flattened LDraw type-2 edge line segment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlattenedEdge {
    /// Line colour with colour 16 already resolved against [`Self::main_color`]. Colour 24 is
    /// kept and means the edge colour of [`Self::main_color`].
    pub color: ColorId,
    /// Effective main colour of the file the line sits in: what colour 16 means there, and the
    /// colour whose edge colour 24 stands for. [`ColorId::MAIN`] means the part's own (placement)
    /// colour, which is only known when the part is placed; see [`line_color_for_placement`].
    pub main_color: ColorId,
    pub v1: Vec3,
    pub v2: Vec3,
}

/// A flattened LDraw type-5 conditional (silhouette) line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlattenedOptionalLine {
    /// Line colour, with the same meaning as [`FlattenedEdge::color`].
    pub color: ColorId,
    /// Effective main colour of the file the line sits in: what colour 16 means there, and the
    /// colour whose edge colour 24 stands for. [`ColorId::MAIN`] means the part's own (placement)
    /// colour, which is only known when the part is placed; see [`line_color_for_placement`].
    pub main_color: ColorId,
    pub v1: Vec3,
    pub v2: Vec3,
    pub c1: Vec3,
    pub c2: Vec3,
}

/// A sub-file or primitive reference encountered during flattening, with its composed transform.
///
/// Preserved so connectivity inference (#22) can locate `stud*.dat` primitives in part-local space.
#[derive(Debug, Clone, PartialEq)]
pub struct SubfileVisit {
    pub part: PartId,
    pub transform: Affine3A,
}

/// A non-fatal problem found while flattening.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlattenWarning {
    /// A type-1 line referenced a file that is neither an embedded MPD block nor in the library.
    /// Its geometry is missing from the mesh; the reference is still listed in `subfile_refs`.
    MissingSubfile {
        /// The file name as written in the reference.
        name: String,
        /// Normalised name of the file containing the reference, if known.
        referenced_from: Option<String>,
    },
}

/// Flattened geometry of an LDraw part or sub-file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FlattenedMesh {
    pub triangles: Vec<FlattenedTriangle>,
    pub edges: Vec<FlattenedEdge>,
    pub optional_lines: Vec<FlattenedOptionalLine>,
    pub subfile_refs: Vec<SubfileVisit>,
    /// Non-fatal problems, such as references to missing sub-files.
    pub warnings: Vec<FlattenWarning>,
    /// Axis-aligned bounding box `(min, max)` in LDU across all vertices.
    pub bounds: Option<(Vec3, Vec3)>,
}

impl FlattenedMesh {
    fn include_point(&mut self, p: Vec3) {
        self.bounds = Some(match self.bounds {
            Some((min, max)) => (min.min(p), max.max(p)),
            None => (p, p),
        });
    }
}

/// Resolves LDraw part/subpart/primitive references by name during flattening.
pub trait PartResolver {
    fn load_part(&self, name: &str) -> Result<Option<Document>, LibraryError>;

    /// Load a shared parsed [`Document`], avoiding cloning when the resolver caches ASTs.
    fn load_part_shared(&self, name: &str) -> Result<Option<Arc<Document>>, LibraryError> {
        Ok(self.load_part(name)?.map(Arc::new))
    }
}

impl PartResolver for PartIndex {
    fn load_part(&self, name: &str) -> Result<Option<Document>, LibraryError> {
        match self.load_document_cached(name)? {
            Some(doc) => Ok(Some((*doc).clone())),
            None => Ok(None),
        }
    }

    fn load_part_shared(&self, name: &str) -> Result<Option<Arc<Document>>, LibraryError> {
        self.load_document_cached(name)
    }
}

/// Simple in-memory [`PartResolver`] useful for unit tests and synthetic fixtures.
#[derive(Debug, Default, Clone)]
pub struct MemoryResolver {
    files: HashMap<String, Document>,
}

impl MemoryResolver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, name: &str, doc: Document) {
        self.files.insert(normalise_part_name(name), doc);
    }
}

impl PartResolver for MemoryResolver {
    fn load_part(&self, name: &str) -> Result<Option<Document>, LibraryError> {
        Ok(self.files.get(&normalise_part_name(name)).cloned())
    }
}

/// [`PartResolver`] that checks an in-memory `overlay` map (for example, custom parts extracted
/// from a `.io` archive) before falling back to `base` (typically a [`PartIndex`]).
pub struct OverlayResolver<'a, P> {
    pub overlay: &'a HashMap<String, Document>,
    pub base: &'a P,
}

impl<P: PartResolver> PartResolver for OverlayResolver<'_, P> {
    fn load_part(&self, name: &str) -> Result<Option<Document>, LibraryError> {
        if let Some(doc) = self.overlay.get(&normalise_part_name(name)) {
            return Ok(Some(doc.clone()));
        }
        self.base.load_part(name)
    }

    fn load_part_shared(&self, name: &str) -> Result<Option<Arc<Document>>, LibraryError> {
        if let Some(doc) = self.overlay.get(&normalise_part_name(name)) {
            return Ok(Some(Arc::new(doc.clone())));
        }
        self.base.load_part_shared(name)
    }
}

fn normalise_part_name(name: &str) -> String {
    crate::ast::normalise_part_key(name)
}

/// Flatten a named part from `resolver` into triangles, edges, and conditional lines.
pub fn flatten_part<R: PartResolver>(
    name: &str,
    root_color: ColorId,
    resolver: &R,
) -> Result<FlattenedMesh, LibraryError> {
    flatten_part_with_lod(name, root_color, resolver, StudDetail::Full)
}

/// Flatten a named part from `resolver` at the requested [`StudDetail`] level.
pub fn flatten_part_with_lod<R: PartResolver>(
    name: &str,
    root_color: ColorId,
    resolver: &R,
    stud_detail: StudDetail,
) -> Result<FlattenedMesh, LibraryError> {
    let Some(doc) = resolver.load_part_shared(name)? else {
        return Err(LibraryError::NotFound(name.to_owned()));
    };
    flatten_root(&doc, Some(name), root_color, resolver, stud_detail)
}

/// Flatten a parsed [`Document`] (resolving external references through `resolver`).
pub fn flatten_document<R: PartResolver>(
    doc: &Document,
    root_color: ColorId,
    resolver: &R,
) -> Result<FlattenedMesh, LibraryError> {
    flatten_root(doc, None, root_color, resolver, StudDetail::Full)
}

fn flatten_root<R: PartResolver>(
    doc: &Document,
    root_name: Option<&str>,
    root_color: ColorId,
    resolver: &R,
    stud_detail: StudDetail,
) -> Result<FlattenedMesh, LibraryError> {
    let mut mesh = FlattenedMesh::default();
    let Some(main) = doc.main_file() else {
        return Ok(mesh);
    };
    // The reference stack holds the normalised names of the files currently being flattened,
    // from the root down. A reference to a name already on the stack is a cycle; a name that
    // was visited and popped again (a diamond such as A->B->D, A->C->D) is not.
    let mut stack: Vec<String> = Vec::new();
    for name in [root_name, main.name.as_deref()].into_iter().flatten() {
        let key = normalise_part_name(name);
        if !stack.contains(&key) {
            stack.push(key);
        }
    }
    flatten_file(
        doc,
        main,
        Affine3A::IDENTITY,
        root_color,
        false,
        true,
        stud_detail,
        &mut stack,
        resolver,
        &mut mesh,
    )?;
    Ok(mesh)
}

#[derive(Debug, Clone, Copy)]
struct BfcState {
    /// `None` = not yet declared, `Some(true)` = certified, `Some(false)` = explicitly NOCERTIFY.
    certified: Option<bool>,
    clip: bool,
    winding: Winding,
    invert_next: bool,
}

impl Default for BfcState {
    fn default() -> Self {
        Self {
            certified: None,
            clip: true,
            winding: Winding::Ccw,
            invert_next: false,
        }
    }
}

impl BfcState {
    fn apply(&mut self, cmd: BfcCommand) {
        match cmd {
            BfcCommand::Certify(w) => {
                self.certified = Some(true);
                self.clip = true;
                self.winding = w;
            }
            BfcCommand::NoCertify => {
                self.certified = Some(false);
                self.clip = false;
            }
            BfcCommand::Clip(opt_w) => {
                self.clip = true;
                if let Some(w) = opt_w {
                    self.winding = w;
                }
            }
            BfcCommand::NoClip => {
                self.clip = false;
            }
            BfcCommand::Winding(w) => {
                self.winding = w;
            }
            BfcCommand::InvertNext => {
                self.invert_next = true;
            }
        }
    }

    fn is_culled(&self) -> bool {
        self.certified == Some(true) && self.clip
    }
}

#[allow(clippy::too_many_arguments)]
fn flatten_file<R: PartResolver>(
    container_doc: &Document,
    file: &LdrFile,
    transform: Affine3A,
    parent_color: ColorId,
    invert_all: bool,
    parent_culled: bool,
    stud_detail: StudDetail,
    stack: &mut Vec<String>,
    resolver: &R,
    out: &mut FlattenedMesh,
) -> Result<(), LibraryError> {
    let mut bfc = BfcState::default();

    for line in &file.lines {
        match line {
            Line::Meta(Meta::Bfc(cmd)) => {
                bfc.apply(*cmd);
            }
            Line::Meta(_) => {}
            Line::SubfileRef(sub) => {
                let invert_next = std::mem::take(&mut bfc.invert_next);
                let local = sub.affine();
                let composed = transform * local;
                let det_neg = local.matrix3.determinant() < 0.0;
                // Per LDraw BFC spec: negative-determinant matrix flips winding, and INVERTNEXT
                // flips it again (XOR).
                let child_invert = invert_all ^ invert_next ^ det_neg;
                let child_color = resolve_line_color(sub.color, parent_color);
                // LDraw BFC spec: culling applies to a sub-file only if every file on the chain
                // from the top part down is certified with clipping on at the point of reference.
                // An uncertified or NOCLIP parent turns culling off for its children.
                let child_culled = parent_culled && bfc.is_culled();

                out.subfile_refs.push(SubfileVisit {
                    part: PartId::new(normalise_part_name(&sub.file)),
                    transform: composed,
                });

                let key = normalise_part_name(&sub.file);
                if stud_detail != StudDetail::Full && is_male_stud_primitive(&key) {
                    if stud_detail == StudDetail::Simplified {
                        emit_simplified_stud(out, child_color, composed, child_invert, child_culled);
                    }
                    continue;
                }
                if stack.contains(&key) {
                    let mut chain = stack.clone();
                    chain.push(key);
                    return Err(LibraryError::ReferenceCycle(chain));
                }
                // Backstop for pathological but acyclic nesting.
                if stack.len() >= MAX_FLATTEN_DEPTH {
                    return Err(LibraryError::NestingTooDeep {
                        name: sub.file.clone(),
                        limit: MAX_FLATTEN_DEPTH,
                    });
                }

                if container_doc.is_mpd
                    && let Some(embedded) = container_doc.find_file(&sub.file)
                {
                    stack.push(key);
                    let result = flatten_file(
                        container_doc,
                        embedded,
                        composed,
                        child_color,
                        child_invert,
                        child_culled,
                        stud_detail,
                        stack,
                        resolver,
                        out,
                    );
                    stack.pop();
                    result?;
                } else if let Some(child_doc) = resolver.load_part_shared(&sub.file)? {
                    if let Some(child_main) = child_doc.main_file() {
                        stack.push(key);
                        let result = flatten_file(
                            &child_doc,
                            child_main,
                            composed,
                            child_color,
                            child_invert,
                            child_culled,
                            stud_detail,
                            stack,
                            resolver,
                            out,
                        );
                        stack.pop();
                        result?;
                    }
                } else {
                    out.warnings.push(FlattenWarning::MissingSubfile {
                        name: sub.file.clone(),
                        referenced_from: stack.last().cloned(),
                    });
                }
            }
            Line::LineSegment(seg) => {
                bfc.invert_next = false;
                let v1 = transform.transform_point3(Vec3::from_array(seg.v1));
                let v2 = transform.transform_point3(Vec3::from_array(seg.v2));
                out.include_point(v1);
                out.include_point(v2);
                out.edges.push(FlattenedEdge {
                    color: resolve_line_color(seg.color, parent_color),
                    main_color: parent_color,
                    v1,
                    v2,
                });
            }
            Line::Triangle(tri) => {
                bfc.invert_next = false;
                let color = resolve_line_color(tri.color, parent_color);
                let p0 = transform.transform_point3(Vec3::from_array(tri.v1));
                let p1 = transform.transform_point3(Vec3::from_array(tri.v2));
                let p2 = transform.transform_point3(Vec3::from_array(tri.v3));
                let flip = (bfc.winding == Winding::Cw) ^ invert_all;
                emit_triangle(out, color, p0, p1, p2, flip, parent_culled && bfc.is_culled());
            }
            Line::Quad(quad) => {
                bfc.invert_next = false;
                let color = resolve_line_color(quad.color, parent_color);
                let p0 = transform.transform_point3(Vec3::from_array(quad.v1));
                let p1 = transform.transform_point3(Vec3::from_array(quad.v2));
                let p2 = transform.transform_point3(Vec3::from_array(quad.v3));
                let p3 = transform.transform_point3(Vec3::from_array(quad.v4));
                let flip = (bfc.winding == Winding::Cw) ^ invert_all;
                emit_triangle(out, color, p0, p1, p2, flip, parent_culled && bfc.is_culled());
                emit_triangle(out, color, p0, p2, p3, flip, parent_culled && bfc.is_culled());
            }
            Line::OptionalLine(opt) => {
                bfc.invert_next = false;
                let v1 = transform.transform_point3(Vec3::from_array(opt.v1));
                let v2 = transform.transform_point3(Vec3::from_array(opt.v2));
                let c1 = transform.transform_point3(Vec3::from_array(opt.c1));
                let c2 = transform.transform_point3(Vec3::from_array(opt.c2));
                out.include_point(v1);
                out.include_point(v2);
                out.optional_lines.push(FlattenedOptionalLine {
                    color: resolve_line_color(opt.color, parent_color),
                    main_color: parent_color,
                    v1,
                    v2,
                    c1,
                    c2,
                });
            }
        }
    }

    Ok(())
}

/// Resolve colour 16 (main/inherited) to the parent's colour.
///
/// Colour 24 (edge/complement) is left as-is: its value is the `EDGE` entry of the parent's main
/// colour in LDConfig, which needs the colour table. Lines carry that main colour in
/// `main_color`, so 24 is resolved later against the right colour, including inside a sub-file
/// referenced with an explicit colour; see [`line_color_for_placement`].
fn resolve_line_color(color: ColorId, parent_color: ColorId) -> ColorId {
    if color == ColorId::MAIN { parent_color } else { color }
}

/// Map a flattened line's `(color, main_color)` to the `(color, parent)` pair to pass to
/// `quickbrick_core::ColorTable::resolve` for a part placed in `placement_color`.
///
/// Colour 16 means the placement colour. Colour 24 resolves to the edge colour of the line's
/// main colour, which is the placement colour unless a sub-file was referenced in another colour.
pub fn line_color_for_placement(color: ColorId, main_color: ColorId, placement_color: ColorId) -> (ColorId, ColorId) {
    let main = if main_color == ColorId::MAIN {
        placement_color
    } else {
        main_color
    };
    let color = if color == ColorId::MAIN { main } else { color };
    (color, main)
}

fn emit_triangle(out: &mut FlattenedMesh, color: ColorId, p0: Vec3, p1: Vec3, p2: Vec3, flip: bool, bfc_culled: bool) {
    let vertices = if flip { [p0, p2, p1] } else { [p0, p1, p2] };
    for v in vertices {
        out.include_point(v);
    }
    let normal = (vertices[1] - vertices[0])
        .cross(vertices[2] - vertices[0])
        .normalize_or_zero();
    out.triangles.push(FlattenedTriangle {
        color,
        vertices,
        normal,
        bfc_culled,
    });
}

/// Returns `true` if `norm_key` refers to a male LDraw stud primitive (`stud.dat`, `stud2.dat`,
/// etc.), excluding underside posts/tubes (`stud3*.dat`, `stud4*.dat`).
/// Returns `true` only for standard 12-LDU-diameter, 4-LDU-tall male system stud primitives
/// that are safe to replace with a 6-sided prism (`StudDetail::Simplified`) or omit
/// (`StudDetail::Omitted`).
///
/// Explicitly excludes underside tubes (`stud3*`, `stud4*`, `stud2s*`, `stud16*`, `stud18*`,
/// `stud21*`, `stud22*`, `stud23*`), underside crosses (`stud12`), and non-system Duplo/Quatro/
/// Scala primitives so underside geometry never turns into upward-protruding bumps on smooth tiles.
fn is_male_stud_primitive(norm_key: &str) -> bool {
    let base = norm_key.rsplit('/').next().unwrap_or(norm_key);
    let Some(stem) = base.strip_suffix(".dat") else {
        return false;
    };
    matches!(
        stem,
        "stud"
            | "studa"
            | "stud-logo"
            | "stud-logo2"
            | "stud-logo3"
            | "stud-logo4"
            | "stud-logo5"
            | "stud2"
            | "stud2a"
            | "stud2-logo"
            | "stud2-logo2"
            | "stud2-logo3"
            | "stud2-logo4"
            | "stud2-logo5"
            | "stud6"
            | "stud6a"
            | "stud9"
            | "stud10"
            | "stud13"
            | "stud15"
            | "stud17"
            | "stud17a"
            | "stud26"
            | "studel"
            | "studh"
            | "studhl"
            | "studhr"
            | "studp01"
            | "studx"
            | "studxa"
    )
}

/// Emit a 6-sided low-poly stud prism (radius 6 LDU, height 4 LDU along `-Y`) for `StudDetail::Simplified`.
fn emit_simplified_stud(out: &mut FlattenedMesh, color: ColorId, transform: Affine3A, invert: bool, bfc_culled: bool) {
    const SIDES: usize = 6;
    const RADIUS: f32 = 6.0;
    const TOP_Y: f32 = -4.0;

    let mut top = [Vec3::ZERO; SIDES];
    let mut bot = [Vec3::ZERO; SIDES];
    for i in 0..SIDES {
        let a = (i as f32 / SIDES as f32) * std::f32::consts::TAU;
        let x = RADIUS * a.cos();
        let z = RADIUS * a.sin();
        top[i] = transform.transform_point3(Vec3::new(x, TOP_Y, z));
        bot[i] = transform.transform_point3(Vec3::new(x, 0.0, z));
    }

    // 6 side quads (12 triangles)
    for i in 0..SIDES {
        let next = (i + 1) % SIDES;
        emit_triangle(out, color, bot[i], bot[next], top[next], invert, bfc_culled);
        emit_triangle(out, color, bot[i], top[next], top[i], invert, bfc_culled);
    }

    // Top cap fan (4 triangles); wound so normals point -Y (LDraw up), matching the outward side faces.
    for i in 1..(SIDES - 1) {
        emit_triangle(out, color, top[0], top[i], top[i + 1], invert, bfc_culled);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_str;

    #[test]
    fn stud_lod_reduces_geometry_while_preserving_subfile_refs() {
        let mut resolver = MemoryResolver::new();
        // Synthetic high-poly stud (30 triangles + 10 edges)
        let mut stud_src = String::from("0 Stud\n0 BFC CERTIFY CCW\n");
        for i in 0..30 {
            let x = i as f32 * 0.1;
            stud_src.push_str(&format!("3 16 {x} 0 0 6 -4 0 0 -4 6\n"));
        }
        for i in 0..10 {
            let x = i as f32 * 0.1;
            stud_src.push_str(&format!("2 24 {x} 0 0 6 -4 0\n"));
        }
        resolver.insert("stud.dat", parse_str(&stud_src, Some("stud.dat")).unwrap());

        let brick_src = "\
0 Brick
0 BFC CERTIFY CCW
4 16 -20 24 -20 20 24 -20 20 24 20 -20 24 20
1 16 -10 0 -10 1 0 0 0 1 0 0 0 1 stud.dat
1 16  10 0  10 1 0 0 0 1 0 0 0 1 stud.dat
";
        resolver.insert("brick.dat", parse_str(brick_src, Some("brick.dat")).unwrap());

        let full = flatten_part_with_lod("brick.dat", ColorId(4), &resolver, StudDetail::Full).unwrap();
        let simp = flatten_part_with_lod("brick.dat", ColorId(4), &resolver, StudDetail::Simplified).unwrap();
        let omit = flatten_part_with_lod("brick.dat", ColorId(4), &resolver, StudDetail::Omitted).unwrap();

        assert_eq!(full.triangles.len(), 2 + 60);
        assert_eq!(full.edges.len(), 20);
        assert_eq!(simp.triangles.len(), 2 + 32); // 16 tris per simplified stud
        assert_eq!(simp.edges.len(), 0);
        assert_eq!(omit.triangles.len(), 2);
        assert_eq!(omit.edges.len(), 0);
        // Subfile refs (used by connectivity inference) are preserved at all LOD levels.
        assert_eq!(full.subfile_refs.len(), 2);
        assert_eq!(simp.subfile_refs.len(), 2);
        assert_eq!(omit.subfile_refs.len(), 2);
    }

    #[test]
    fn simplified_stud_cap_faces_up_and_sides_face_outward() {
        let mut mesh = FlattenedMesh::default();
        emit_simplified_stud(&mut mesh, ColorId(4), Affine3A::IDENTITY, false, true);
        assert_eq!(mesh.triangles.len(), 16);
        let (mut caps, mut sides) = (0, 0);
        for tri in &mesh.triangles {
            let ys: Vec<f32> = tri.vertices.iter().map(|v| v.y).collect();
            if ys.iter().all(|y| (*y + 4.0).abs() < 1e-4) {
                caps += 1;
                assert!(tri.normal.y < -0.99, "cap normal {:?}", tri.normal);
            } else {
                sides += 1;
                let centroid = (tri.vertices[0] + tri.vertices[1] + tri.vertices[2]) / 3.0;
                let radial = Vec3::new(centroid.x, 0.0, centroid.z);
                assert!(tri.normal.dot(radial) > 0.0, "side normal {:?} not outward", tri.normal);
            }
        }
        assert_eq!((caps, sides), (4, 12));
    }

    #[test]
    fn underside_tubes_and_non_system_studs_are_not_simplified() {
        for male in [
            "stud.dat",
            "studa.dat",
            "stud2.dat",
            "stud2a.dat",
            "stud6.dat",
            "stud10.dat",
        ] {
            assert!(is_male_stud_primitive(male), "{male} should be a male stud");
        }
        for non_male in [
            "stud3.dat",
            "stud4.dat",
            "stud2s.dat",
            "stud2s2.dat",
            "stud12.dat",
            "stud16.dat",
            "stud16a.dat",
            "stud18a.dat",
            "stud20.dat",
            "stud21a.dat",
            "stud22a.dat",
            "stud23.dat",
        ] {
            assert!(
                !is_male_stud_primitive(non_male),
                "{non_male} must not be treated as a male stud"
            );
        }
    }
}
