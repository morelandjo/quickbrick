//! Undoable clipboard (copy, cut, paste), clone, delete, and nudge operations (issue #28).

use crate::selection::SelectionState;
use eframe::egui;
use quickbrick_core::{Affine3A, Command, CommandError, CommandStack, Model, Placement, PlacementId, Vec3};

/// Text written to the OS clipboard on copy/cut. egui-winit only emits [`egui::Event::Paste`]
/// for `Ctrl+V` when the OS clipboard holds text, so this marker makes a later paste arrive;
/// the pasted parts always come from the in-app [`Clipboard`], whatever the text is.
pub const OS_CLIPBOARD_MARKER: &str = "quickbrick-parts";

/// Clipboard action requested by an egui input event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardAction {
    Copy,
    Cut,
    Paste,
}

/// Map an egui input event to a clipboard action.
///
/// With egui-winit's default `clipboard_shortcuts`, `Ctrl/Cmd+C/X/V` arrive as
/// [`egui::Event::Copy`], [`egui::Event::Cut`] and [`egui::Event::Paste`] (or
/// [`egui::Event::PasteImage`] when the OS clipboard holds only an image), never as key events.
pub fn clipboard_action(event: &egui::Event) -> Option<ClipboardAction> {
    match event {
        egui::Event::Copy => Some(ClipboardAction::Copy),
        egui::Event::Cut => Some(ClipboardAction::Cut),
        egui::Event::Paste(_) | egui::Event::PasteImage(_) => Some(ClipboardAction::Paste),
        _ => None,
    }
}

/// In-app clipboard holding copied placements with their relative transforms and colours.
#[derive(Debug, Clone, Default)]
pub struct Clipboard {
    entries: Vec<Placement>,
}

impl Clipboard {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Copy all selected placements into the clipboard; returns the number copied.
    pub fn copy(&mut self, model: &Model, selection: &SelectionState) -> usize {
        self.entries = model
            .placements()
            .iter()
            .filter(|p| selection.contains(p.id))
            .cloned()
            .collect();
        self.entries.len()
    }

    /// Cut selected placements: copies them to the clipboard, removes them via `CommandStack`,
    /// and clears the selection.
    pub fn cut(
        &mut self,
        model: &mut Model,
        stack: &mut CommandStack,
        selection: &mut SelectionState,
    ) -> Result<usize, CommandError> {
        let count = self.copy(model, selection);
        if count == 0 {
            return Ok(0);
        }
        delete_selection(model, stack, selection)
    }

    /// Paste clipboard entries offset by `offset` via `CommandStack`, selecting the newly created placements.
    pub fn paste(
        &self,
        model: &mut Model,
        stack: &mut CommandStack,
        selection: &mut SelectionState,
        offset: Vec3,
    ) -> Result<Vec<PlacementId>, CommandError> {
        if self.entries.is_empty() {
            return Ok(Vec::new());
        }
        insert_copies(model, stack, selection, &self.entries, offset)
    }
}

/// Clone all currently selected placements offset by `offset` via a single undoable batch command.
pub fn clone_selection(
    model: &mut Model,
    stack: &mut CommandStack,
    selection: &mut SelectionState,
    offset: Vec3,
) -> Result<Vec<PlacementId>, CommandError> {
    let sources: Vec<Placement> = model
        .placements()
        .iter()
        .filter(|p| selection.contains(p.id))
        .cloned()
        .collect();
    if sources.is_empty() {
        return Ok(Vec::new());
    }
    insert_copies(model, stack, selection, &sources, offset)
}

/// Delete all currently selected placements via a single undoable batch command.
pub fn delete_selection(
    model: &mut Model,
    stack: &mut CommandStack,
    selection: &mut SelectionState,
) -> Result<usize, CommandError> {
    let ids: Vec<PlacementId> = model
        .placements()
        .iter()
        .filter(|p| selection.contains(p.id))
        .map(|p| p.id)
        .collect();
    if ids.is_empty() {
        return Ok(0);
    }
    let count = ids.len();
    let cmds: Vec<Command> = ids.into_iter().map(Command::Remove).collect();
    let cmd = if cmds.len() == 1 {
        cmds.into_iter().next().unwrap_or(Command::Batch(Vec::new()))
    } else {
        Command::Batch(cmds)
    };
    stack.execute(model, cmd)?;
    selection.clear();
    Ok(count)
}

/// Translate all currently selected placements by `delta` via a single undoable batch command.
pub fn nudge_selection(
    model: &mut Model,
    stack: &mut CommandStack,
    selection: &SelectionState,
    delta: Vec3,
) -> Result<usize, CommandError> {
    let offset = Affine3A::from_translation(delta);
    let cmds: Vec<Command> = model
        .placements()
        .iter()
        .filter(|p| selection.contains(p.id))
        .map(|p| Command::Transform {
            id: p.id,
            from: p.transform,
            to: offset * p.transform,
        })
        .collect();
    if cmds.is_empty() {
        return Ok(0);
    }
    let count = cmds.len();
    let cmd = if cmds.len() == 1 {
        cmds.into_iter().next().unwrap_or(Command::Batch(Vec::new()))
    } else {
        Command::Batch(cmds)
    };
    stack.execute(model, cmd)?;
    Ok(count)
}

/// Select every placement in `model`.
pub fn select_all(model: &Model, selection: &mut SelectionState) {
    selection.clear();
    for p in model.placements() {
        selection.select_single(p.id, true);
    }
}

fn insert_copies(
    model: &mut Model,
    stack: &mut CommandStack,
    selection: &mut SelectionState,
    sources: &[Placement],
    offset: Vec3,
) -> Result<Vec<PlacementId>, CommandError> {
    let shift = Affine3A::from_translation(offset);
    let step = model.last_step();
    let mut new_ids = Vec::with_capacity(sources.len());
    let mut cmds = Vec::with_capacity(sources.len());

    for src in sources {
        let id = model.allocate_id()?;
        new_ids.push(id);
        cmds.push(Command::add(Placement {
            id,
            part: src.part.clone(),
            color: src.color,
            transform: shift * src.transform,
            step,
        }));
    }

    let cmd = if cmds.len() == 1 {
        cmds.into_iter().next().unwrap_or(Command::Batch(Vec::new()))
    } else {
        Command::Batch(cmds)
    };
    stack.execute(model, cmd)?;

    selection.clear();
    for &id in &new_ids {
        selection.select_single(id, true);
    }
    Ok(new_ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use quickbrick_core::{ColorId, PartId};

    #[test]
    fn copy_cut_paste_clone_delete_and_nudge_are_all_undoable() {
        let mut model = Model::new();
        let mut stack = CommandStack::new();
        let mut sel = SelectionState::default();
        let mut clip = Clipboard::default();

        let id1 = model
            .insert(PartId::from("3001.dat"), ColorId(4), Affine3A::IDENTITY)
            .unwrap();
        sel.select_single(id1, false);

        // Copy + Paste (offset +20 X) -> 2 parts, undo returns to 1.
        assert_eq!(clip.copy(&model, &sel), 1);
        let pasted = clip
            .paste(&mut model, &mut stack, &mut sel, Vec3::new(20.0, 0.0, 0.0))
            .unwrap();
        assert_eq!(pasted.len(), 1);
        assert_eq!(model.len(), 2);
        assert!(stack.undo(&mut model).unwrap());
        assert_eq!(model.len(), 1);

        // Clone -> 2 parts, undo returns to 1.
        sel.select_single(id1, false);
        let cloned = clone_selection(&mut model, &mut stack, &mut sel, Vec3::new(0.0, -24.0, 0.0)).unwrap();
        assert_eq!(cloned.len(), 1);
        assert_eq!(model.len(), 2);

        // Nudge cloned brick by +20 X -> undoable.
        assert_eq!(
            nudge_selection(&mut model, &mut stack, &sel, Vec3::new(20.0, 0.0, 0.0)).unwrap(),
            1
        );
        assert_eq!(
            Vec3::from(model.get(cloned[0]).unwrap().transform.translation),
            Vec3::new(20.0, -24.0, 0.0)
        );
        assert!(stack.undo(&mut model).unwrap());
        assert_eq!(
            Vec3::from(model.get(cloned[0]).unwrap().transform.translation),
            Vec3::new(0.0, -24.0, 0.0)
        );

        // Cut -> removes selected brick (back to 1), undo restores it (2).
        assert_eq!(clip.cut(&mut model, &mut stack, &mut sel).unwrap(), 1);
        assert_eq!(model.len(), 1);
        assert!(stack.undo(&mut model).unwrap());
        assert_eq!(model.len(), 2);

        // Select all + Delete -> 0 parts, undo restores both (2).
        select_all(&model, &mut sel);
        assert_eq!(sel.len(), 2);
        assert_eq!(delete_selection(&mut model, &mut stack, &mut sel).unwrap(), 2);
        assert!(model.is_empty());
        assert!(stack.undo(&mut model).unwrap());
        assert_eq!(model.len(), 2);
    }

    #[test]
    fn clipboard_events_map_to_actions() {
        assert_eq!(clipboard_action(&egui::Event::Copy), Some(ClipboardAction::Copy));
        assert_eq!(clipboard_action(&egui::Event::Cut), Some(ClipboardAction::Cut));
        assert_eq!(
            clipboard_action(&egui::Event::Paste("anything".to_owned())),
            Some(ClipboardAction::Paste)
        );
        assert_eq!(clipboard_action(&egui::Event::Text("v".to_owned())), None);
        assert_eq!(
            clipboard_action(&egui::Event::Key {
                key: egui::Key::V,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::COMMAND,
            }),
            None
        );
    }

    #[test]
    fn pasted_and_cloned_bricks_join_the_last_step() {
        let mut model = Model::new();
        for step in 0..3 {
            model
                .insert_at_step(PartId::from("3001.dat"), ColorId(4), Affine3A::IDENTITY, step)
                .unwrap();
        }
        let mut stack = CommandStack::new();
        let mut sel = SelectionState::default();
        let mut clip = Clipboard::default();
        let steps = |m: &Model| m.placements().iter().map(|p| p.step).collect::<Vec<_>>();

        sel.select_single(model.placements()[0].id, false);
        sel.select_single(model.placements()[1].id, true);
        clip.copy(&model, &sel);
        clone_selection(&mut model, &mut stack, &mut sel, Vec3::X).unwrap();
        assert_eq!(steps(&model), [0, 1, 2, 2, 2]);
        clip.paste(&mut model, &mut stack, &mut sel, Vec3::Y).unwrap();
        assert_eq!(steps(&model), [0, 1, 2, 2, 2, 2, 2]);

        // Undoing a delete of several bricks keeps their original steps.
        select_all(&model, &mut sel);
        delete_selection(&mut model, &mut stack, &mut sel).unwrap();
        assert!(stack.undo(&mut model).unwrap());
        assert_eq!(steps(&model), [0, 1, 2, 2, 2, 2, 2]);
    }
}
