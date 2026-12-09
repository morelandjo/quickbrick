//! Integration tests for model open/save (#10) and part flattening with BFC (#8).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use quickbrick_core::{Affine3A, ColorDef, ColorFinish, ColorId, ColorTable, EdgeColorSpec, Vec3};
use quickbrick_ldraw::{
    FlattenWarning, LibraryError, MemoryResolver, flatten_document, flatten_part, line_color_for_placement,
    open_model_str, parse_str, save_model_mpd,
};
use std::path::PathBuf;

fn fixture_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(rel)
}

#[test]
fn opens_mpd_with_submodels_flattened_and_saves_valid_mpd() {
    let src = std::fs::read_to_string(fixture_path("multi_part.mpd")).unwrap();
    let model = open_model_str(&src, Some("multi_part.mpd")).unwrap();

    // main model references sub assembly (2 parts) + 1 direct 3001.dat = 3 placements.
    assert_eq!(model.len(), 3);

    // First placement came from sub assembly with colour 16 -> inherited Red (4) from main.
    assert_eq!(model.placements()[0].part.as_str(), "3003.dat");
    assert_eq!(model.placements()[0].color, ColorId(4));
    assert_eq!(model.placements()[0].transform.transform_point3(Vec3::ZERO), Vec3::ZERO);

    // Second placement in sub assembly has direct RGB 0x2FF8800 and y = -24.
    assert_eq!(model.placements()[1].part.as_str(), "3003.dat");
    assert_eq!(model.placements()[1].color, ColorId::from_direct_rgb(0xFF, 0x88, 0x00));
    assert_eq!(
        model.placements()[1].transform.transform_point3(Vec3::ZERO),
        Vec3::new(0.0, -24.0, 0.0)
    );

    // Third placement is direct 3001.dat in colour 14 at x = 40.
    assert_eq!(model.placements()[2].part.as_str(), "3001.dat");
    assert_eq!(model.placements()[2].color, ColorId(14));
    assert_eq!(
        model.placements()[2].transform.transform_point3(Vec3::ZERO),
        Vec3::new(40.0, 0.0, 0.0)
    );

    // Save back to valid MPD and reopen; placements (part, color, transform) must match.
    let saved_mpd = save_model_mpd(&model, "saved.mpd").unwrap();
    let doc = parse_str(&saved_mpd, Some("saved.mpd")).unwrap();
    assert!(doc.is_mpd);
    let reopened = open_model_str(&saved_mpd, Some("saved.mpd")).unwrap();
    assert_eq!(reopened.len(), model.len());
    for (orig, back) in model.placements().iter().zip(reopened.placements()) {
        assert_eq!(orig.part, back.part);
        assert_eq!(orig.color, back.color);
        assert_eq!(orig.transform, back.transform);
    }
}

#[test]
fn flattens_triangles_quads_edges_optional_lines_and_bfc_winding() {
    let mut resolver = MemoryResolver::new();

    // Child subpart: one CCW triangle in the XZ plane (normal should point -Y in LDraw coords:
    // (10,0,0)-(0,0,0) x (0,0,10)-(0,0,0) = (10,0,0) x (0,0,10) = (0,-100,0) -> normal (0,-1,0)).
    let sub_src = "\
0 Subpart
0 BFC CERTIFY CCW
3 16 0 0 0 10 0 0 0 0 10
2 24 0 0 0 10 0 0
5 24 0 0 0 0 0 10 10 0 0 -10 0 0
";
    resolver.insert("s/sub.dat", parse_str(sub_src, Some("s/sub.dat")).unwrap());

    // Parent part exercises:
    // 1. Direct quad in CCW -> 2 triangles (bfc_culled = true)
    // 2. Direct triangle in CW -> flipped winding
    // 3. Subfile normal (1 tri)
    // 4. Subfile with INVERTNEXT (1 tri, flipped)
    // 5. Subfile with negative-determinant mirror in X (1 tri, flipped)
    // 6. Subfile with BOTH INVERTNEXT and negative-determinant mirror (double flip -> unflipped)
    // 7. Triangle under NOCLIP (bfc_culled = false)
    let root_src = "\
0 Root Part
0 BFC CERTIFY CCW
4 16 0 0 0 10 0 0 10 0 10 0 0 10
0 BFC CW
3 16 0 0 0 10 0 0 0 0 10
0 BFC CCW
1 16 0 0 0 1 0 0 0 1 0 0 0 1 s\\sub.dat
0 BFC INVERTNEXT
1 16 0 0 0 1 0 0 0 1 0 0 0 1 s\\sub.dat
1 16 0 0 0 -1 0 0 0 1 0 0 0 1 s\\sub.dat
0 BFC INVERTNEXT
1 16 0 0 0 -1 0 0 0 1 0 0 0 1 s\\sub.dat
0 BFC NOCLIP
3 16 0 0 0 10 0 0 0 0 10
";
    resolver.insert("root.dat", parse_str(root_src, Some("root.dat")).unwrap());

    let mesh = flatten_part("root.dat", ColorId(4), &resolver).unwrap();

    // 2 (quad) + 1 (CW) + 4 (4 subfile refs * 1 tri) + 1 (NOCLIP) = 8 triangles
    assert_eq!(mesh.triangles.len(), 8);
    assert_eq!(mesh.edges.len(), 4);
    assert_eq!(mesh.optional_lines.len(), 4);
    assert_eq!(mesh.subfile_refs.len(), 4);

    // All triangles inherited Red (4).
    assert!(mesh.triangles.iter().all(|t| t.color == ColorId(4)));

    // Quad triangles (indices 0, 1): normal (0, -1, 0), culled.
    assert_eq!(mesh.triangles[0].normal, Vec3::new(0.0, -1.0, 0.0));
    assert_eq!(mesh.triangles[1].normal, Vec3::new(0.0, -1.0, 0.0));
    assert!(mesh.triangles[0].bfc_culled);

    // CW triangle (index 2): flipped -> normal (0, +1, 0).
    assert_eq!(mesh.triangles[2].normal, Vec3::new(0.0, 1.0, 0.0));

    // Subfile normal (index 3): normal (0, -1, 0).
    assert_eq!(mesh.triangles[3].normal, Vec3::new(0.0, -1.0, 0.0));

    // Subfile INVERTNEXT (index 4): flipped -> normal (0, +1, 0).
    assert_eq!(mesh.triangles[4].normal, Vec3::new(0.0, 1.0, 0.0));

    // Subfile mirrored in X (index 5): mirror reverses geometric cross product AND det_neg flips
    // vertex order, restoring outward normal (0, -1, 0)!
    assert_eq!(mesh.triangles[5].normal, Vec3::new(0.0, -1.0, 0.0));

    // Subfile mirrored in X + INVERTNEXT (index 6): flips relative to index 5 -> (0, +1, 0).
    assert_eq!(mesh.triangles[6].normal, Vec3::new(0.0, 1.0, 0.0));

    // NOCLIP triangle (index 7): bfc_culled == false.
    assert!(!mesh.triangles[7].bfc_culled);

    // Bounds check: X spans [-10, 10], Y is 0, Z spans [0, 10].
    let (min, max) = mesh.bounds.unwrap();
    assert_eq!(min, Vec3::new(-10.0, 0.0, 0.0));
    assert_eq!(max, Vec3::new(10.0, 0.0, 10.0));

    // Subfile visits preserve transforms.
    assert_eq!(mesh.subfile_refs[0].part.as_str(), "s/sub.dat");
    assert_eq!(mesh.subfile_refs[0].transform, Affine3A::IDENTITY);
}

#[test]
fn flatten_rejects_mpd_block_that_references_itself_twice() {
    // Without a reference stack this would recurse 2^64 times.
    let src = "\
0 FILE a.ldr
0 Self referencing block
1 16 0 0 0 1 0 0 0 1 0 0 0 1 a.ldr
1 16 0 0 0 1 0 0 0 1 0 0 0 1 A.LDR
3 16 0 0 0 10 0 0 0 0 10
";
    let doc = parse_str(src, Some("a.mpd")).unwrap();
    let start = std::time::Instant::now();
    let err = flatten_document(&doc, ColorId(4), &MemoryResolver::new()).unwrap_err();
    assert!(
        matches!(&err, LibraryError::ReferenceCycle(chain) if chain == &["a.ldr".to_owned(), "a.ldr".to_owned()]),
        "unexpected error: {err}"
    );
    assert!(start.elapsed() < std::time::Duration::from_secs(1));
}

#[test]
fn flatten_rejects_indirect_library_cycle() {
    let mut resolver = MemoryResolver::new();
    resolver.insert(
        "a.dat",
        parse_str("0 A\n1 16 0 0 0 1 0 0 0 1 0 0 0 1 b.dat\n", Some("a.dat")).unwrap(),
    );
    resolver.insert(
        "b.dat",
        parse_str("0 B\n1 16 0 0 0 1 0 0 0 1 0 0 0 1 a.dat\n", Some("b.dat")).unwrap(),
    );
    let err = flatten_part("a.dat", ColorId(4), &resolver).unwrap_err();
    assert!(
        matches!(err, LibraryError::ReferenceCycle(_)),
        "unexpected error: {err}"
    );
}

#[test]
fn flatten_accepts_diamond_references() {
    // A -> B, A -> C, B -> D, C -> D: D is reached twice but is never its own ancestor.
    let src = "\
0 FILE a.ldr
1 16 0 0 0 1 0 0 0 1 0 0 0 1 b.ldr
1 16 0 0 0 1 0 0 0 1 0 0 0 1 c.ldr

0 FILE b.ldr
1 16 0 0 0 1 0 0 0 1 0 0 0 1 d.ldr

0 FILE c.ldr
1 16 0 0 0 1 0 0 0 1 0 0 0 1 d.ldr

0 FILE d.ldr
3 16 0 0 0 10 0 0 0 0 10
";
    let doc = parse_str(src, Some("diamond.mpd")).unwrap();
    let mesh = flatten_document(&doc, ColorId(4), &MemoryResolver::new()).unwrap();
    assert_eq!(mesh.triangles.len(), 2);
    assert_eq!(mesh.subfile_refs.len(), 4);
}

#[test]
fn bfc_culling_requires_whole_chain_certified() {
    let mut resolver = MemoryResolver::new();
    let prim = "0 Certified primitive\n0 BFC CERTIFY CCW\n3 16 0 0 0 10 0 0 0 0 10\n";
    resolver.insert("p/prim.dat", parse_str(prim, Some("p/prim.dat")).unwrap());

    // Uncertified part referencing a certified primitive: not culled.
    let uncertified = "0 Uncertified part\n1 16 0 0 0 1 0 0 0 1 0 0 0 1 p\\prim.dat\n";
    resolver.insert("unc.dat", parse_str(uncertified, Some("unc.dat")).unwrap());
    let mesh = flatten_part("unc.dat", ColorId(4), &resolver).unwrap();
    assert_eq!(mesh.triangles.len(), 1);
    assert!(!mesh.triangles[0].bfc_culled);

    // Certified part: reference under NOCLIP is not culled, reference after CLIP is.
    let noclip = "\
0 Certified part with NOCLIP
0 BFC CERTIFY CCW
0 BFC NOCLIP
1 16 0 0 0 1 0 0 0 1 0 0 0 1 p\\prim.dat
0 BFC CLIP
1 16 0 0 0 1 0 0 0 1 0 0 0 1 p\\prim.dat
";
    resolver.insert("noclip.dat", parse_str(noclip, Some("noclip.dat")).unwrap());
    let mesh = flatten_part("noclip.dat", ColorId(4), &resolver).unwrap();
    assert_eq!(mesh.triangles.len(), 2);
    assert!(!mesh.triangles[0].bfc_culled);
    assert!(mesh.triangles[1].bfc_culled);

    // Grandchild: certified top -> uncertified middle -> certified primitive is not culled.
    let top = "0 Top\n0 BFC CERTIFY CCW\n1 16 0 0 0 1 0 0 0 1 0 0 0 1 unc.dat\n";
    resolver.insert("top.dat", parse_str(top, Some("top.dat")).unwrap());
    let mesh = flatten_part("top.dat", ColorId(4), &resolver).unwrap();
    assert!(!mesh.triangles[0].bfc_culled);
}

#[test]
fn flatten_collects_missing_subfile_as_warning() {
    let mut resolver = MemoryResolver::new();
    let src = "\
0 Part with a missing reference
1 16 0 0 0 1 0 0 0 1 0 0 0 1 s\\gone.dat
3 16 0 0 0 10 0 0 0 0 10
";
    resolver.insert("p.dat", parse_str(src, Some("p.dat")).unwrap());
    let mesh = flatten_part("p.dat", ColorId(4), &resolver).unwrap();
    assert_eq!(mesh.triangles.len(), 1);
    assert_eq!(
        mesh.warnings,
        vec![FlattenWarning::MissingSubfile {
            name: "s\\gone.dat".to_owned(),
            referenced_from: Some("p.dat".to_owned()),
        }]
    );
}

fn colour(code: u32, rgb: [u8; 3], edge: [u8; 3]) -> ColorDef {
    ColorDef {
        code: ColorId(code),
        name: format!("c{code}"),
        rgb,
        edge: EdgeColorSpec::Rgb(edge),
        alpha: 255,
        luminance: 0,
        finish: ColorFinish::Solid,
    }
}

#[test]
fn edge_colour_24_resolves_against_the_sub_file_reference_colour() {
    let mut table = ColorTable::new();
    table.insert(colour(0, [0x1B, 0x2A, 0x34], [0x80, 0x80, 0x80]));
    table.insert(colour(4, [0xC9, 0x1A, 0x09], [0x33, 0x33, 0x33]));

    // The sub-file is referenced in colour 0, so its 24 lines are colour 0's edge and its 16
    // lines are colour 0 itself.
    let sub_src = "0 sub\n\
        2 24 0 0 0 1 0 0\n\
        5 24 0 0 0 0 1 0 1 1 0 -1 1 0\n\
        2 16 0 0 0 0 0 1\n";
    // The brick has a 24 edge of its own (the placement colour's edge) and an explicit
    // colour-4 edge.
    let brick_src = "0 brick\n\
        2 24 0 0 0 2 0 0\n\
        2 4 0 0 0 0 2 0\n\
        1 0 0 0 0 1 0 0 0 1 0 0 0 1 sub.dat\n";
    let mut resolver = MemoryResolver::new();
    resolver.insert("sub.dat", parse_str(sub_src, Some("sub.dat")).unwrap());
    resolver.insert("brick.dat", parse_str(brick_src, Some("brick.dat")).unwrap());

    // Flatten in colour 16 (as the app and mesh cache do) and place the brick in colour 4.
    let mesh = flatten_part("brick.dat", ColorId::MAIN, &resolver).unwrap();
    let placement = ColorId(4);
    let rgb = |color: ColorId, main: ColorId| {
        let (c, parent) = line_color_for_placement(color, main, placement);
        table.resolve(c, parent).unwrap().rgb
    };

    assert_eq!(mesh.edges.len(), 4);
    // Brick's own 24 edge: colour 4's edge colour.
    assert_eq!(mesh.edges[0].color, ColorId::EDGE);
    assert_eq!(rgb(mesh.edges[0].color, mesh.edges[0].main_color), [0x33, 0x33, 0x33]);
    // Explicit colour-4 edge keeps colour 4.
    assert_eq!(mesh.edges[1].color, ColorId(4));
    assert_eq!(rgb(mesh.edges[1].color, mesh.edges[1].main_color), [0xC9, 0x1A, 0x09]);
    // Sub-file 24 edge: colour 0's edge colour, not colour 4's.
    assert_eq!(mesh.edges[2].main_color, ColorId(0));
    assert_eq!(rgb(mesh.edges[2].color, mesh.edges[2].main_color), [0x80, 0x80, 0x80]);
    // Sub-file 16 edge: colour 0 itself.
    assert_eq!(mesh.edges[3].color, ColorId(0));
    assert_eq!(rgb(mesh.edges[3].color, mesh.edges[3].main_color), [0x1B, 0x2A, 0x34]);
    // Sub-file 24 conditional line: colour 0's edge colour.
    assert_eq!(mesh.optional_lines.len(), 1);
    let opt = mesh.optional_lines[0];
    assert_eq!(rgb(opt.color, opt.main_color), [0x80, 0x80, 0x80]);
}
