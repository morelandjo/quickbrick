//! Integration tests for `quickbrick-ldraw` against hand-written fixtures.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use quickbrick_core::{ColorId, Vec3};
use quickbrick_ldraw::{
    BfcCommand, ColourFinish, EdgeColour, Line, Meta, ParseErrorKind, Winding, parse_bytes, parse_str,
};
use std::path::PathBuf;

fn fixture_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(rel)
}

fn read_fixture(rel: &str) -> String {
    std::fs::read_to_string(fixture_path(rel)).unwrap()
}

#[test]
fn parses_simple_model() {
    let src = read_fixture("simple_model.ldr");
    let doc = parse_str(&src, Some("simple_model.ldr")).unwrap();
    assert!(!doc.is_mpd);
    assert_eq!(doc.files.len(), 1);

    let file = doc.main_file().unwrap();
    assert_eq!(file.name.as_deref(), Some("simple_model.ldr"));

    let subfiles: Vec<_> = file
        .lines
        .iter()
        .filter_map(|l| match l {
            Line::SubfileRef(r) => Some(r),
            _ => None,
        })
        .collect();
    assert_eq!(subfiles.len(), 2);
    assert_eq!(subfiles[0].color, ColorId(4));
    assert_eq!(subfiles[0].file, "3001.dat");
    assert_eq!(
        subfiles[1].affine().transform_point3(Vec3::ZERO),
        Vec3::new(0.0, -24.0, 0.0)
    );

    let steps = file
        .lines
        .iter()
        .filter(|l| matches!(l, Line::Meta(Meta::Step)))
        .count();
    assert_eq!(steps, 2);
}

#[test]
fn parses_synthetic_part_with_all_line_types_and_bfc() {
    let src = read_fixture("synthetic_part.dat");
    let doc = parse_str(&src, Some("synthetic_part.dat")).unwrap();
    let file = doc.main_file().unwrap();

    assert!(
        file.lines
            .iter()
            .any(|l| matches!(l, Line::Meta(Meta::LDrawOrg(s)) if s == "Unofficial_Part"))
    );
    assert!(
        file.lines
            .iter()
            .any(|l| matches!(l, Line::Meta(Meta::Category(c)) if c == "Brick"))
    );
    assert!(file.lines.iter().any(|l| matches!(
        l,
        Line::Meta(Meta::Keywords(kw))
            if kw == &["test", "box", "synthetic", "unit cube"]
    )));

    let bfc_cmds: Vec<_> = file
        .lines
        .iter()
        .filter_map(|l| match l {
            Line::Meta(Meta::Bfc(cmd)) => Some(*cmd),
            _ => None,
        })
        .collect();
    assert_eq!(
        bfc_cmds,
        vec![
            BfcCommand::Certify(Winding::Ccw),
            BfcCommand::InvertNext,
            BfcCommand::NoClip,
            BfcCommand::Clip(Some(Winding::Cw)),
            BfcCommand::Winding(Winding::Ccw),
        ]
    );

    let tri_count = file.lines.iter().filter(|l| matches!(l, Line::Triangle(_))).count();
    let quad_count = file.lines.iter().filter(|l| matches!(l, Line::Quad(_))).count();
    let edge_count = file.lines.iter().filter(|l| matches!(l, Line::LineSegment(_))).count();
    let opt_count = file.lines.iter().filter(|l| matches!(l, Line::OptionalLine(_))).count();
    let sub_count = file.lines.iter().filter(|l| matches!(l, Line::SubfileRef(_))).count();

    assert_eq!(tri_count, 4);
    assert_eq!(quad_count, 1);
    assert_eq!(edge_count, 2);
    assert_eq!(opt_count, 1);
    assert_eq!(sub_count, 1);
}

#[test]
fn parses_multi_part_mpd_and_direct_rgb() {
    let src = read_fixture("multi_part.mpd");
    let doc = parse_str(&src, Some("multi_part.mpd")).unwrap();
    assert!(doc.is_mpd);
    assert_eq!(doc.files.len(), 2);

    let main = doc.main_file().unwrap();
    assert_eq!(main.name.as_deref(), Some("main model.ldr"));

    let sub = doc.find_file("SUB ASSEMBLY.LDR").unwrap();
    assert_eq!(sub.name.as_deref(), Some("sub assembly.ldr"));

    let direct_ref = sub
        .lines
        .iter()
        .filter_map(|l| match l {
            Line::SubfileRef(r) => Some(r),
            _ => None,
        })
        .nth(1)
        .unwrap();
    assert_eq!(direct_ref.color, ColorId::from_direct_rgb(0xFF, 0x88, 0x00));
}

#[test]
fn parses_ldconfig_sample_colours() {
    let src = read_fixture("ldconfig_sample.ldr");
    let doc = parse_str(&src, Some("ldconfig_sample.ldr")).unwrap();
    let file = doc.main_file().unwrap();

    let colours: Vec<_> = file
        .lines
        .iter()
        .filter_map(|l| match l {
            Line::Meta(Meta::Colour(c)) => Some(c),
            _ => None,
        })
        .collect();
    assert_eq!(colours.len(), 13);

    // Trans_Clear (code 47, alpha 128)
    let trans = colours.iter().find(|c| c.code == ColorId(47)).unwrap();
    assert_eq!(trans.name, "Trans_Clear");
    assert_eq!(trans.value, [0xFC, 0xFC, 0xFC]);
    assert_eq!(trans.edge, EdgeColour::Rgb([0xBD, 0xBD, 0xBD]));
    assert_eq!(trans.alpha, Some(128));

    // Glow_In_Dark_Opaque (luminance 15)
    let glow = colours.iter().find(|c| c.code == ColorId(21)).unwrap();
    assert_eq!(glow.luminance, Some(15));

    // Finishes
    assert_eq!(
        colours.iter().find(|c| c.code == ColorId(334)).unwrap().finish,
        Some(ColourFinish::Chrome)
    );
    assert_eq!(
        colours.iter().find(|c| c.code == ColorId(297)).unwrap().finish,
        Some(ColourFinish::Pearlescent)
    );
    assert_eq!(
        colours.iter().find(|c| c.code == ColorId(256)).unwrap().finish,
        Some(ColourFinish::Rubber)
    );
    assert_eq!(
        colours.iter().find(|c| c.code == ColorId(80)).unwrap().finish,
        Some(ColourFinish::Metal)
    );
    assert_eq!(
        colours.iter().find(|c| c.code == ColorId(179)).unwrap().finish,
        Some(ColourFinish::MatteMetallic)
    );
    assert!(matches!(
        colours.iter().find(|c| c.code == ColorId(132)).unwrap().finish,
        Some(ColourFinish::Material(ref s)) if s.starts_with("SPECKLE")
    ));

    // Edge referencing a color code instead of #RRGGBB
    let main_col = colours.iter().find(|c| c.code == ColorId::MAIN).unwrap();
    assert_eq!(main_col.edge, EdgeColour::Code(ColorId(0)));
}

#[test]
fn parses_edge_cases_bom_crlf_and_spaces() {
    let raw = read_fixture("edge_cases.ldr");
    let with_bom_crlf = format!("\u{FEFF}{}", raw.replace('\n', "\r\n"));
    let doc = parse_bytes(with_bom_crlf.as_bytes(), Some("edge_cases.ldr")).unwrap();
    let file = doc.main_file().unwrap();

    let sub = file
        .lines
        .iter()
        .find_map(|l| match l {
            Line::SubfileRef(r) => Some(r),
            _ => None,
        })
        .unwrap();
    assert_eq!(sub.file, "my part with spaces.dat");
    assert!((sub.transform[0] - 1e-5).abs() < 1e-9);
    assert_eq!(sub.transform[1], -25.0);

    assert!(
        file.lines
            .iter()
            .any(|l| matches!(l, Line::Meta(Meta::Write(s)) if s == "Build step message"))
    );
    assert!(
        file.lines
            .iter()
            .any(|l| matches!(l, Line::Meta(Meta::Print(s)) if s == "Legacy print message"))
    );
    assert!(file.lines.iter().any(|l| matches!(l, Line::Meta(Meta::Clear))));
    assert!(file.lines.iter().any(|l| matches!(l, Line::Meta(Meta::Pause))));
    assert!(file.lines.iter().any(|l| matches!(l, Line::Meta(Meta::Save))));
}

#[test]
fn reports_file_and_line_on_invalid_fixtures() {
    let err = parse_str(&read_fixture("invalid/bad_line_type.ldr"), Some("bad_line_type.ldr")).unwrap_err();
    assert_eq!(err.file.as_deref(), Some("bad_line_type.ldr"));
    assert_eq!(err.line, 2);
    assert_eq!(err.kind, ParseErrorKind::UnknownLineType("9".to_owned()));

    let err = parse_str(&read_fixture("invalid/short_subfile.ldr"), Some("short_subfile.ldr")).unwrap_err();
    assert_eq!(err.file.as_deref(), Some("short_subfile.ldr"));
    assert_eq!(err.line, 3);
    assert_eq!(
        err.kind,
        ParseErrorKind::WrongFieldCount {
            line_type: 1,
            expected: 15,
            found: 8,
        }
    );

    let err = parse_str(&read_fixture("invalid/bad_float.ldr"), Some("bad_float.ldr")).unwrap_err();
    assert_eq!(err.file.as_deref(), Some("bad_float.ldr"));
    assert_eq!(err.line, 2);
    assert_eq!(
        err.kind,
        ParseErrorKind::BadNumber {
            field: 6,
            value: "not_a_number".to_owned(),
        }
    );
}

#[test]
fn lowercase_file_comment_is_not_mpd_framing() {
    let src = "0 My model\n0 file made by hand\n1 16 0 0 0 1 0 0 0 1 0 0 0 1 part.dat\n";
    let doc = parse_str(src, Some("m.ldr")).unwrap();
    assert!(!doc.is_mpd);
    assert_eq!(doc.files.len(), 1);
    let file = doc.main_file().unwrap();
    assert_eq!(file.name.as_deref(), Some("m.ldr"));
    assert_eq!(file.lines.len(), 3);
    assert!(matches!(&file.lines[1], Line::Meta(Meta::Comment(c)) if c == "file made by hand"));
}

#[test]
fn mpd_error_reports_outer_name_absolute_line_and_block() {
    let src = "0 FILE a.ldr\n0 x\n0 FILE b.ldr\n3 16 0 0 0 1 1 1 bad 0 0\n";
    let err = parse_str(src, Some("m.mpd")).unwrap_err();
    assert_eq!(err.file.as_deref(), Some("m.mpd"));
    assert_eq!(err.line, 4);
    assert_eq!(err.block.as_deref(), Some("b.ldr"));
    assert!(err.to_string().starts_with("m.mpd:4 (in block b.ldr): "));
}

#[test]
fn non_bfc_statement_after_bfc_word_is_comment() {
    let doc = parse_str("0 BFC is used here\n0 BFC CERTIFY CCW\n", None).unwrap();
    let file = doc.main_file().unwrap();
    assert!(matches!(&file.lines[0], Line::Meta(Meta::Comment(c)) if c == "BFC is used here"));
    assert!(matches!(
        &file.lines[1],
        Line::Meta(Meta::Bfc(BfcCommand::Certify(Winding::Ccw)))
    ));
}

#[test]
fn colour_keeps_unknown_tokens_but_rejects_malformed_known_fields() {
    let doc = parse_str(
        "0 !COLOUR Test_X CODE 7 VALUE #010203 EDGE 0 SHINE 3 FLAGGED ALPHA 9\n",
        None,
    )
    .unwrap();
    let Line::Meta(Meta::Colour(c)) = &doc.main_file().unwrap().lines[0] else {
        panic!("expected colour meta");
    };
    assert_eq!(c.alpha, Some(9));
    assert_eq!(
        c.extra,
        vec![
            ("SHINE".to_owned(), "3".to_owned()),
            ("FLAGGED".to_owned(), String::new())
        ]
    );

    let err = parse_str("0 !COLOUR Bad CODE 7 VALUE nothex EDGE 0\n", None).unwrap_err();
    assert!(matches!(err.kind, ParseErrorKind::BadColourMeta(_)));
}
