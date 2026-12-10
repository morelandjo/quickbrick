//! Command bus and undo/redo stack (RFC 0001, decision D4).
//!
//! All model mutations flow through [`Command`] and [`CommandStack`] so GUI actions,
//! MCP tools, and tests share a single undoable edit path.

use crate::{Affine3A, ColorId, Model, Placement, PlacementId};
use std::fmt;

/// Error returned when a [`Command`] cannot be applied to a [`Model`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandError {
    /// Attempted to add a placement whose [`PlacementId`] is already present.
    DuplicatePlacement(PlacementId),
    /// Attempted to modify or remove a [`PlacementId`] that does not exist in the model.
    MissingPlacement(PlacementId),
    /// Attempted to insert a placement at an explicit index past the end of the model (`index > len`).
    IndexOutOfBounds { index: usize, len: usize },
    /// The model's [`PlacementId`] space is exhausted, so no new placement ID can be allocated.
    IdSpaceExhausted,
}

impl From<crate::IdOverflowError> for CommandError {
    fn from(_: crate::IdOverflowError) -> Self {
        Self::IdSpaceExhausted
    }
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicatePlacement(id) => write!(f, "placement {id} already exists"),
            Self::MissingPlacement(id) => write!(f, "placement {id} not found"),
            Self::IndexOutOfBounds { index, len } => {
                write!(f, "insertion index {index} out of bounds for model of length {len}")
            }
            Self::IdSpaceExhausted => write!(f, "placement ID space exhausted"),
        }
    }
}

impl std::error::Error for CommandError {}

/// An invertible edit operation on a [`Model`].
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// Insert a placement (optionally at a specific index to preserve exact order on undo).
    Add { placement: Placement, index: Option<usize> },
    /// Remove an existing placement by ID.
    Remove(PlacementId),
    /// Change a placement's transform from `from` to `to`.
    Transform {
        id: PlacementId,
        from: Affine3A,
        to: Affine3A,
    },
    /// Change a placement's color from `from` to `to`.
    Recolour {
        id: PlacementId,
        from: ColorId,
        to: ColorId,
    },
    /// Apply a sequence of commands atomically as a single undoable step.
    Batch(Vec<Command>),
}

impl Command {
    /// Convenience constructor for adding a placement at the end of the model.
    pub fn add(placement: Placement) -> Self {
        Self::Add { placement, index: None }
    }

    /// Apply this command to `model`, returning the exact inverse command on success.
    ///
    /// For [`Command::Batch`], if any sub-command fails, all previously applied sub-commands
    /// in the batch are rolled back before returning the error.
    pub fn apply(&self, model: &mut Model) -> Result<Self, CommandError> {
        match self {
            Self::Add { placement, index } => {
                if let Some(idx) = *index
                    && idx > model.len()
                {
                    return Err(CommandError::IndexOutOfBounds {
                        index: idx,
                        len: model.len(),
                    });
                }
                let inserted = match *index {
                    Some(idx) => model.insert_at_with_id(idx, placement.clone()),
                    None => model.insert_with_id(placement.clone()),
                };
                if !inserted {
                    return Err(CommandError::DuplicatePlacement(placement.id));
                }
                Ok(Self::Remove(placement.id))
            }
            Self::Remove(id) => {
                let Some((index, removed)) = model.remove_with_index(*id) else {
                    return Err(CommandError::MissingPlacement(*id));
                };
                Ok(Self::Add {
                    placement: removed,
                    index: Some(index),
                })
            }
            Self::Transform { id, to, .. } => {
                let Some(p) = model.get_mut(*id) else {
                    return Err(CommandError::MissingPlacement(*id));
                };
                // The inverse restores the value actually in the model, never the caller-supplied `from`.
                let old = std::mem::replace(&mut p.transform, *to);
                Ok(Self::Transform {
                    id: *id,
                    from: *to,
                    to: old,
                })
            }
            Self::Recolour { id, to, .. } => {
                let Some(p) = model.get_mut(*id) else {
                    return Err(CommandError::MissingPlacement(*id));
                };
                let old = std::mem::replace(&mut p.color, *to);
                Ok(Self::Recolour {
                    id: *id,
                    from: *to,
                    to: old,
                })
            }
            Self::Batch(commands) => {
                let mut inverses = Vec::with_capacity(commands.len());
                for cmd in commands {
                    match cmd.apply(model) {
                        Ok(inv) => inverses.push(inv),
                        Err(err) => {
                            // Roll back already-applied commands in reverse order.
                            for inv in inverses.into_iter().rev() {
                                let _ = inv.apply(model);
                            }
                            return Err(err);
                        }
                    }
                }
                inverses.reverse();
                Ok(Self::Batch(inverses))
            }
        }
    }
}

#[derive(Debug, Clone)]
struct UndoEntry {
    command: Command,
    inverse: Command,
}

/// Undo/redo command stack operating on a [`Model`].
#[derive(Debug, Clone, Default)]
pub struct CommandStack {
    undo_stack: Vec<UndoEntry>,
    redo_stack: Vec<Command>,
}

impl CommandStack {
    /// Create an empty command stack.
    pub const fn new() -> Self {
        Self {
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    /// Execute `command` on `model`, pushing it onto the undo stack and clearing redo history.
    pub fn execute(&mut self, model: &mut Model, command: Command) -> Result<(), CommandError> {
        let inverse = command.apply(model)?;
        self.undo_stack.push(UndoEntry { command, inverse });
        self.redo_stack.clear();
        Ok(())
    }

    /// Undo the most recent command. Returns `Ok(true)` if a command was undone, `Ok(false)` if empty.
    pub fn undo(&mut self, model: &mut Model) -> Result<bool, CommandError> {
        let Some(entry) = self.undo_stack.last() else {
            return Ok(false);
        };
        entry.inverse.apply(model)?;
        if let Some(entry) = self.undo_stack.pop() {
            self.redo_stack.push(entry.command);
        }
        Ok(true)
    }

    /// Redo the most recently undone command. Returns `Ok(true)` if a command was redone, `Ok(false)` if empty.
    pub fn redo(&mut self, model: &mut Model) -> Result<bool, CommandError> {
        let Some(command) = self.redo_stack.last() else {
            return Ok(false);
        };
        let inverse = command.apply(model)?;
        if let Some(command) = self.redo_stack.pop() {
            self.undo_stack.push(UndoEntry { command, inverse });
        }
        Ok(true)
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn undo_len(&self) -> usize {
        self.undo_stack.len()
    }

    pub fn redo_len(&self) -> usize {
        self.redo_stack.len()
    }

    pub fn clear(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PartId, Vec3};

    /// Small deterministic xorshift64 PRNG for property-style undo/redo tests.
    struct Rng(u64);

    impl Rng {
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn next_usize(&mut self, bound: usize) -> usize {
            (self.next_u64() as usize) % bound
        }

        fn next_transform(&mut self) -> Affine3A {
            let tx = ((self.next_u64() % 21) as i32 - 10) as f32 * 20.0;
            let ty = -((self.next_u64() % 10) as i32) as f32 * 8.0;
            let tz = ((self.next_u64() % 21) as i32 - 10) as f32 * 20.0;
            Affine3A::from_translation(Vec3::new(tx, ty, tz))
        }
    }

    fn gen_random_command(rng: &mut Rng, model: &mut Model, allow_batch: bool) -> Command {
        let max_choice = if allow_batch { 5 } else { 4 };
        let choice = if model.is_empty() {
            0
        } else {
            rng.next_usize(max_choice)
        };

        match choice {
            0 => {
                let id = model.allocate_id().unwrap();
                let part_num = 3001 + (rng.next_u64() % 5);
                let index = if rng.next_u64().is_multiple_of(2) {
                    Some(rng.next_usize(model.len() + 1))
                } else {
                    None
                };
                Command::Add {
                    placement: Placement {
                        id,
                        part: PartId::from(format!("{part_num}.dat")),
                        color: ColorId((rng.next_u64() % 16) as u32),
                        transform: rng.next_transform(),
                        step: 0,
                    },
                    index,
                }
            }
            1 => {
                let idx = rng.next_usize(model.len());
                Command::Remove(model.placements()[idx].id)
            }
            2 => {
                let idx = rng.next_usize(model.len());
                let p = &model.placements()[idx];
                Command::Transform {
                    id: p.id,
                    from: p.transform,
                    to: rng.next_transform(),
                }
            }
            3 => {
                let idx = rng.next_usize(model.len());
                let p = &model.placements()[idx];
                Command::Recolour {
                    id: p.id,
                    from: p.color,
                    to: ColorId((rng.next_u64() % 72) as u32),
                }
            }
            _ => {
                // Build a valid batch of 1..=3 non-conflicting commands on a cloned model.
                let mut shadow = model.clone();
                let count = 1 + rng.next_usize(3);
                let mut cmds = Vec::with_capacity(count);
                for _ in 0..count {
                    let c = gen_random_command(rng, &mut shadow, false);
                    let _ = c.apply(&mut shadow);
                    cmds.push(c);
                }
                // Advance the real model's ID counter past anything allocated in shadow.
                for p in shadow.placements() {
                    while model.peek_next_id() <= p.id.raw() {
                        let _ = model.allocate_id().unwrap();
                    }
                }
                Command::Batch(cmds)
            }
        }
    }

    #[test]
    fn property_random_command_sequences_undo_to_initial_state() {
        let mut rng = Rng(0x517C_C1B7_2722_0A95);

        for _trial in 0..100 {
            let mut model = Model::new();
            let mut stack = CommandStack::new();

            // Seed with a few initial placements so initial_model is non-empty too.
            let seed_count = rng.next_usize(4);
            for _ in 0..seed_count {
                model
                    .insert(PartId::from("3001.dat"), ColorId(4), rng.next_transform())
                    .unwrap();
            }
            let initial_placements = model.placements().to_vec();

            let steps = 1 + rng.next_usize(40);
            for _ in 0..steps {
                // Periodically inject an invalid command (out-of-bounds index, duplicate ID, or
                // missing ID) and verify it fails cleanly without mutating model or history.
                if rng.next_usize(6) == 0 {
                    let before_placements = model.placements().to_vec();
                    let before_undo = stack.undo_len();
                    let before_redo = stack.redo_len();
                    let bad_cmd = match rng.next_usize(3) {
                        0 => Command::Add {
                            placement: Placement {
                                id: model.allocate_id().unwrap(),
                                part: PartId::from("3001.dat"),
                                color: ColorId(4),
                                transform: Affine3A::IDENTITY,
                                step: 0,
                            },
                            index: Some(model.len() + 1),
                        },
                        1 if !model.is_empty() => Command::add(model.placements()[0].clone()),
                        _ => Command::Remove(PlacementId::from_raw(999_999)),
                    };
                    assert!(stack.execute(&mut model, bad_cmd).is_err());
                    assert_eq!(model.placements(), before_placements.as_slice());
                    assert_eq!(stack.undo_len(), before_undo);
                    assert_eq!(stack.redo_len(), before_redo);
                }
                let cmd = gen_random_command(&mut rng, &mut model, true);
                stack.execute(&mut model, cmd).unwrap();
            }
            let final_placements = model.placements().to_vec();
            assert_eq!(stack.undo_len(), steps);
            assert!(!stack.can_redo());

            // Undo everything back to the start.
            while stack.undo(&mut model).unwrap() {}
            assert_eq!(model.placements(), initial_placements.as_slice());
            assert!(!stack.can_undo());
            assert_eq!(stack.redo_len(), steps);

            // Redo everything forward to the final state.
            while stack.redo(&mut model).unwrap() {}
            assert_eq!(model.placements(), final_placements.as_slice());

            // Undo everything back to the start a second time.
            while stack.undo(&mut model).unwrap() {}
            assert_eq!(model.placements(), initial_placements.as_slice());
        }
    }

    #[test]
    fn batch_failure_rolls_back_atomically() {
        let mut model = Model::new();
        let mut stack = CommandStack::new();
        let id1 = model
            .insert(PartId::from("3001.dat"), ColorId(4), Affine3A::IDENTITY)
            .unwrap();
        let before = model.placements().to_vec();

        let bad_batch = Command::Batch(vec![
            Command::Recolour {
                id: id1,
                from: ColorId(4),
                to: ColorId(14),
            },
            Command::Remove(PlacementId::from_raw(999)),
        ]);

        let err = stack.execute(&mut model, bad_batch).unwrap_err();
        assert_eq!(err, CommandError::MissingPlacement(PlacementId::from_raw(999)));
        assert_eq!(model.placements(), before.as_slice());
        assert!(!stack.can_undo());
    }

    #[test]
    fn executing_new_command_clears_redo_stack() {
        let mut model = Model::new();
        let mut stack = CommandStack::new();
        let id = model.allocate_id().unwrap();
        stack
            .execute(
                &mut model,
                Command::add(Placement {
                    id,
                    part: PartId::from("3001.dat"),
                    color: ColorId(4),
                    transform: Affine3A::IDENTITY,
                    step: 0,
                }),
            )
            .unwrap();
        assert!(stack.undo(&mut model).unwrap());
        assert!(stack.can_redo());

        let id2 = model.allocate_id().unwrap();
        stack
            .execute(
                &mut model,
                Command::add(Placement {
                    id: id2,
                    part: PartId::from("3002.dat"),
                    color: ColorId(1),
                    transform: Affine3A::IDENTITY,
                    step: 0,
                }),
            )
            .unwrap();
        assert!(!stack.can_redo());
        assert_eq!(model.len(), 1);
    }

    fn one_placement(model: &mut Model, transform: Affine3A, color: ColorId) -> PlacementId {
        let id = model.allocate_id().unwrap();
        assert!(model.insert_with_id(Placement {
            id,
            part: PartId::from("3001.dat"),
            color,
            transform,
            step: 0,
        }));
        id
    }

    #[test]
    fn transform_undo_uses_actual_model_value_not_stale_from() {
        let mut model = Model::new();
        let mut stack = CommandStack::new();
        let t0 = Affine3A::from_translation(Vec3::new(20.0, 0.0, 0.0));
        let stale = Affine3A::from_translation(Vec3::new(999.0, 0.0, 0.0));
        let t1 = Affine3A::from_translation(Vec3::new(0.0, -24.0, 40.0));
        let id = one_placement(&mut model, t0, ColorId(4));
        stack
            .execute(
                &mut model,
                Command::Transform {
                    id,
                    from: stale,
                    to: t1,
                },
            )
            .unwrap();
        assert_eq!(model.get(id).unwrap().transform, t1);
        assert!(stack.undo(&mut model).unwrap());
        assert_eq!(model.get(id).unwrap().transform, t0);
        assert!(stack.redo(&mut model).unwrap());
        assert_eq!(model.get(id).unwrap().transform, t1);
        assert!(stack.undo(&mut model).unwrap());
        assert_eq!(model.get(id).unwrap().transform, t0);
    }

    #[test]
    fn recolour_undo_uses_actual_model_value_not_stale_from() {
        let mut model = Model::new();
        let mut stack = CommandStack::new();
        let id = one_placement(&mut model, Affine3A::IDENTITY, ColorId(4));
        stack
            .execute(
                &mut model,
                Command::Recolour {
                    id,
                    from: ColorId(15),
                    to: ColorId(1),
                },
            )
            .unwrap();
        assert_eq!(model.get(id).unwrap().color, ColorId(1));
        assert!(stack.undo(&mut model).unwrap());
        assert_eq!(model.get(id).unwrap().color, ColorId(4));
    }

    #[test]
    fn failed_undo_keeps_entry_on_stack() {
        let mut model = Model::new();
        let mut stack = CommandStack::new();
        let id = one_placement(&mut model, Affine3A::IDENTITY, ColorId(4));
        let to = Affine3A::from_translation(Vec3::new(20.0, 0.0, 0.0));
        stack
            .execute(
                &mut model,
                Command::Transform {
                    id,
                    from: Affine3A::IDENTITY,
                    to,
                },
            )
            .unwrap();
        assert!(model.remove(id).is_some());

        let err = stack.undo(&mut model).unwrap_err();
        assert_eq!(err, CommandError::MissingPlacement(id));
        assert_eq!(stack.undo_len(), 1);
        assert_eq!(stack.redo_len(), 0);
    }

    #[test]
    fn id_allocation_failure_is_an_error_and_leaves_model_unchanged() {
        let mut model = Model::new();
        assert!(model.insert_with_id(Placement {
            id: PlacementId::from_raw(u64::MAX),
            part: PartId::from("3001.dat"),
            color: ColorId(4),
            transform: Affine3A::IDENTITY,
            step: 0,
        }));
        let before = model.clone();
        let err: CommandError = model.allocate_id().unwrap_err().into();
        assert_eq!(err, CommandError::IdSpaceExhausted);
        assert!(
            model
                .insert(PartId::from("3001.dat"), ColorId(4), Affine3A::IDENTITY)
                .is_err()
        );
        assert_eq!(model, before);
    }
}
