//! Wires `quickbrick-connect` snap-info collection to the libraries `quickbrick-ldraw` reads:
//! LDraw files from the [`PartIndex`], shadow files from the [`ShadowLibrary`] (D5).

use quickbrick_connect::{PartConnectivity, SnapResolver, resolve_connectivity};
use quickbrick_core::{ColorId, PartId};
use quickbrick_ldraw::{LibraryError, PartIndex, ShadowLibrary, flatten_part};

/// [`SnapResolver`] over an LDraw [`PartIndex`] and an optional LDCad [`ShadowLibrary`].
pub struct LibrarySnapResolver<'a> {
    pub index: &'a PartIndex,
    pub shadow: Option<&'a ShadowLibrary>,
}

impl SnapResolver for LibrarySnapResolver<'_> {
    fn ldraw_text(&self, name: &str) -> Option<String> {
        let bytes = self.index.read_entry_bytes(name).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn shadow_text(&self, name: &str) -> Option<String> {
        self.shadow?.read_text(name).ok().flatten()
    }
}

/// Resolve a part's connectivity: shadow data (inherited through its references) first, else
/// inference from the flattened part's `stud*.dat` references and bounds.
pub fn part_connectivity(
    index: &PartIndex,
    shadow: Option<&ShadowLibrary>,
    part: &str,
) -> Result<PartConnectivity, LibraryError> {
    let mesh = flatten_part(part, ColorId::MAIN, index)?;
    let refs: Vec<_> = mesh
        .subfile_refs
        .iter()
        .map(|v| (v.part.clone(), v.transform))
        .collect();
    let resolver = LibrarySnapResolver { index, shadow };
    Ok(resolve_connectivity(
        PartId::from(part),
        Some(&resolver),
        &refs,
        mesh.bounds,
        None,
    ))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use quickbrick_connect::ConnectivitySource;
    use quickbrick_ldraw::{LibrarySource, locate_shadow_library};
    use std::path::PathBuf;

    /// Real-data check: needs `ldraw/complete.zip` and `ldraw/shadow.zip` at the workspace root
    /// (`quickbrick-cli library fetch`). Run with `cargo test -p quickbrick-cli -- --ignored`.
    #[test]
    #[ignore = "needs the LDraw library and LDCad Shadow Library downloaded to ./ldraw"]
    fn brick_3001_gets_inherited_shadow_studs() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../ldraw");
        let Some(shadow) = locate_shadow_library(Some(&dir.join("shadow.zip"))) else {
            eprintln!("skipping: no shadow library at {}", dir.display());
            return;
        };
        let index = PartIndex::build(LibrarySource::Zip(dir.join("complete.zip"))).unwrap();

        let conn = part_connectivity(&index, Some(&shadow), "3001.dat").unwrap();
        assert_eq!(conn.source, ConnectivitySource::Shadow);
        for x in [-30.0f32, -10.0, 10.0, 30.0] {
            for z in [-10.0f32, 10.0] {
                assert!(
                    conn.studs().any(|s| (s.position.x - x).abs() < 0.01
                        && s.position.y.abs() < 0.01
                        && (s.position.z - z).abs() < 0.01),
                    "missing stud at ({x}, 0, {z}): {conn:?}"
                );
            }
        }
    }
}
