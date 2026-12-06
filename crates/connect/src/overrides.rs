//! Hand-written connectivity override file parser (documented in `docs/formats/connectivity-overrides.md`).

use crate::connector::{ConnectivitySource, Connector, ConnectorKind, Gender, PartConnectivity};
use quickbrick_core::{Mat3A, Vec3};
use std::collections::HashMap;
use std::fmt;

/// How an override entry modifies shadow/inferred connectivity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverrideMode {
    Replace,
    Append,
}

/// Override definition for a single part.
#[derive(Debug, Clone, PartialEq)]
pub struct PartOverride {
    pub mode: OverrideMode,
    pub connectors: Vec<Connector>,
}

/// Error returned when parsing a connectivity override file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverrideParseError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for OverrideParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "override line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for OverrideParseError {}

/// Collection of per-part connectivity overrides.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConnectivityOverrides {
    entries: HashMap<String, PartOverride>,
}

impl ConnectivityOverrides {
    pub fn new() -> Self {
        Self::default()
    }

    /// Parse override text in the format documented in `docs/formats/connectivity-overrides.md`.
    pub fn parse(input: &str) -> Result<Self, OverrideParseError> {
        let mut entries: HashMap<String, PartOverride> = HashMap::new();
        let mut current_part: Option<String> = None;

        for (idx, raw) in input.lines().enumerate() {
            let line_no = idx + 1;
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let tokens: Vec<&str> = trimmed.split_whitespace().collect();
            if tokens[0].eq_ignore_ascii_case("part") {
                if tokens.len() != 3 {
                    return Err(OverrideParseError {
                        line: line_no,
                        message: "expected `part <id> <replace|append>`".to_owned(),
                    });
                }
                let mode = if tokens[2].eq_ignore_ascii_case("replace") {
                    OverrideMode::Replace
                } else if tokens[2].eq_ignore_ascii_case("append") {
                    OverrideMode::Append
                } else {
                    return Err(OverrideParseError {
                        line: line_no,
                        message: format!("unknown override mode {:?}", tokens[2]),
                    });
                };
                let key = normalise_id(tokens[1]);
                entries.insert(
                    key.clone(),
                    PartOverride {
                        mode,
                        connectors: Vec::new(),
                    },
                );
                current_part = Some(key);
                continue;
            }

            let Some(part_key) = &current_part else {
                return Err(OverrideParseError {
                    line: line_no,
                    message: "connector line before any `part` directive".to_owned(),
                });
            };
            if tokens.len() != 4 {
                return Err(OverrideParseError {
                    line: line_no,
                    message: "expected `<kind> <x> <y> <z>`".to_owned(),
                });
            }

            let x = parse_f32(tokens[1], line_no)?;
            let y = parse_f32(tokens[2], line_no)?;
            let z = parse_f32(tokens[3], line_no)?;
            let pos = Vec3::new(x, y, z);

            let connector = match tokens[0].to_ascii_lowercase().as_str() {
                "stud" => Connector::stud(pos, Mat3A::IDENTITY),
                "tube" => Connector::tube(pos, Mat3A::IDENTITY),
                "pin" => simple_connector(ConnectorKind::Pin, Gender::Male, pos, 6.0, 20.0),
                "pin_hole" => simple_connector(ConnectorKind::PinHole, Gender::Female, pos, 6.0, 20.0),
                "axle" => simple_connector(ConnectorKind::Axle, Gender::Male, pos, 6.0, 20.0),
                "axle_hole" => simple_connector(ConnectorKind::AxleHole, Gender::Female, pos, 6.0, 20.0),
                "clip" => simple_connector(ConnectorKind::Clip, Gender::Female, pos, 4.0, 8.0),
                "bar" => simple_connector(ConnectorKind::Bar, Gender::Male, pos, 4.0, 8.0),
                other => {
                    return Err(OverrideParseError {
                        line: line_no,
                        message: format!("unknown connector kind {other:?}"),
                    });
                }
            };

            if let Some(entry) = entries.get_mut(part_key) {
                entry.connectors.push(connector);
            }
        }

        Ok(Self { entries })
    }

    pub fn get(&self, part_id: &str) -> Option<&PartOverride> {
        self.entries.get(&normalise_id(part_id))
    }

    /// Apply any matching override to `base`, returning the updated [`PartConnectivity`].
    pub fn apply(&self, mut base: PartConnectivity) -> PartConnectivity {
        let Some(ov) = self.get(base.part.as_str()) else {
            return base;
        };
        match ov.mode {
            OverrideMode::Replace => {
                base.connectors = ov.connectors.clone();
            }
            OverrideMode::Append => {
                base.connectors.extend(ov.connectors.iter().cloned());
            }
        }
        base.source = ConnectivitySource::Override;
        base
    }
}

fn simple_connector(kind: ConnectorKind, gender: Gender, position: Vec3, radius: f32, length: f32) -> Connector {
    Connector {
        kind,
        gender,
        position,
        orientation: Mat3A::IDENTITY,
        radius,
        length,
        id: None,
    }
}

fn parse_f32(raw: &str, line: usize) -> Result<f32, OverrideParseError> {
    raw.parse::<f32>().map_err(|_| OverrideParseError {
        line,
        message: format!("invalid number {raw:?}"),
    })
}

fn normalise_id(id: &str) -> String {
    id.trim().replace('\\', "/").to_ascii_lowercase()
}
