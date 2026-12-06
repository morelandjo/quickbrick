//! Core connectivity data types for parts and connectors (issue #22, D5).

use quickbrick_core::{Mat3A, PartId, Vec3};

/// Mating gender of a connector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Gender {
    Male,
    Female,
    Neutral,
}

/// Functional kind of a brick connector.
///
/// MVP snapping (#23) uses `Stud` and `Tube`; Technic kinds (`Pin`, `Axle`, `Clip`, `Bar`)
/// are loaded from LDCad shadow metadata and reserved for M7.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ConnectorKind {
    Stud,
    Tube,
    Pin,
    PinHole,
    Axle,
    AxleHole,
    Clip,
    Bar,
    Generic(String),
}

/// Where a part's connectivity data originated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectivitySource {
    /// Loaded from LDCad Shadow Library `0 !LDCAD SNAP_*` metadata.
    Shadow,
    /// Inferred from LDraw `stud*.dat` primitives and bottom bounding footprint.
    Inferred,
    /// Modified or replaced by a QuickBrick override file.
    Override,
}

/// A single snap connector in part-local LDU coordinates (`-Y` up).
#[derive(Debug, Clone, PartialEq)]
pub struct Connector {
    pub kind: ConnectorKind,
    pub gender: Gender,
    pub position: Vec3,
    pub orientation: Mat3A,
    pub radius: f32,
    pub length: f32,
    pub id: Option<String>,
}

impl Connector {
    /// Convenience constructor for a standard system stud (male, radius 6 LDU, length 4 LDU).
    pub fn stud(position: Vec3, orientation: Mat3A) -> Self {
        Self {
            kind: ConnectorKind::Stud,
            gender: Gender::Male,
            position,
            orientation,
            radius: 6.0,
            length: 4.0,
            id: None,
        }
    }

    /// Convenience constructor for a standard bottom tube/stud receptor (female, radius 6 LDU, length 4 LDU).
    pub fn tube(position: Vec3, orientation: Mat3A) -> Self {
        Self {
            kind: ConnectorKind::Tube,
            gender: Gender::Female,
            position,
            orientation,
            radius: 6.0,
            length: 4.0,
            id: None,
        }
    }
}

/// Complete connectivity description for one LDraw part.
#[derive(Debug, Clone, PartialEq)]
pub struct PartConnectivity {
    pub part: PartId,
    pub connectors: Vec<Connector>,
    pub source: ConnectivitySource,
}

impl PartConnectivity {
    pub fn new(part: PartId, connectors: Vec<Connector>, source: ConnectivitySource) -> Self {
        Self {
            part,
            connectors,
            source,
        }
    }

    /// Iterate over all male system studs on this part.
    pub fn studs(&self) -> impl Iterator<Item = &Connector> {
        self.connectors
            .iter()
            .filter(|c| c.kind == ConnectorKind::Stud && c.gender == Gender::Male)
    }

    /// Iterate over all female system tube/stud receptors on this part.
    pub fn tubes(&self) -> impl Iterator<Item = &Connector> {
        self.connectors
            .iter()
            .filter(|c| c.kind == ConnectorKind::Tube && c.gender == Gender::Female)
    }
}
